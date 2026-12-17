use super::*;
use crate::core::{
    PermissionMode, RuntimeContextSource, RuntimeContextUpdate, test_support::configured_home,
};
use rig_core::{
    completion::{CompletionResponse, FinishReason as RigFinish},
    message::{AssistantContent, ToolFunction, ToolName},
};

fn response(arguments: &str, finish: RigFinish) -> CompletionResponse {
    let call = rig_core::message::ToolCall::from_wire(
        "call",
        ToolFunction::parse(ToolName::new("write").unwrap(), arguments),
    );
    CompletionResponse::new(
        vec![AssistantContent::ToolCall(call)],
        Default::default(),
        rig_core::message::Origin::new("openai-chat", "openai", "test"),
        json!({}),
    )
    .with_finish_reason(finish)
}
#[test]
fn truncation_never_executes_tools_even_with_valid_arguments() {
    let error = rig_backend::validate_response(&response("{}", RigFinish::Length)).unwrap_err();
    assert!(error.is::<OutputTokenLimit>());
    assert!(error.to_string().contains("tool calls were not executed"));
    assert!(!is_network_error(&error));

    let empty = CompletionResponse::new(
        vec![],
        Default::default(),
        rig_core::message::Origin::new("openai-chat", "openai", "test"),
        json!({}),
    )
    .with_finish_reason(RigFinish::Length);
    let error = rig_backend::validate_response_with_limit(&empty, Some(57)).unwrap_err();
    assert!(error.is::<OutputTokenLimit>());
    assert_eq!(
        error.to_string(),
        "Model response reached the output token limit (57 tokens)"
    );
}
#[test]
fn native_remote_compaction_output_is_rejected() {
    let response = CompletionResponse::new(
        vec![AssistantContent::Opaque(rig_core::message::Opaque {
            item: json!({"type":"compaction", "encrypted_content":"private-native-checkpoint"}),
            replay: true,
        })],
        Default::default(),
        rig_core::message::Origin::new("openai.responses", "openai", "test"),
        json!({}),
    )
    .with_finish_reason(RigFinish::Stop);
    let error = rig_backend::validate_response(&response).unwrap_err();
    assert!(error.to_string().contains("no longer supported"));
    assert!(!format!("{error:#}").contains("private-native-checkpoint"));
    assert!(!is_network_error(&error));
}

#[test]
fn complete_malformed_arguments_remain_available_for_error_feedback() {
    let response = response("{\"path\":", RigFinish::ToolCalls);
    rig_backend::validate_response(&response).unwrap();
    assert!(
        response
            .tool_calls()
            .next()
            .unwrap()
            .function
            .invalid_arguments
            .is_some()
    );
}

#[tokio::test]
async fn summaries_preserve_the_selected_thinking_level() {
    use crate::core::config;
    let home = configured_home();
    let (config, models) = config::load(home.path()).await.unwrap();
    let mut selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    selection.model.reasoning = true;
    selection.model.thinking_level_map.clear();
    for thinking in ["off", "low", "high", "max"] {
        selection.thinking = thinking.into();
        let request =
            summarization_request(&selection, provider, "summarize", "transcript".into(), 8192);
        assert_eq!(request.reasoning.as_deref(), Some(thinking));
        assert_eq!(request.max_output_tokens, 8192);
        assert!(request.tools.is_empty());
        assert_eq!(selection.thinking, thinking);
    }
    selection.model.reasoning = false;
    assert!(
        summarization_request(&selection, provider, "summarize", "transcript".into(), 8192)
            .reasoning
            .is_none()
    );
}

#[tokio::test]
async fn thinking_display_labels_never_change_foreground_or_summary_effort() {
    let home = configured_home();
    let (config, models) = crate::core::config::load(home.path()).await.unwrap();
    let mut selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    selection.model.reasoning = true;
    selection.model.thinking_level_map = [
        ("low".into(), Some("Quick".into())),
        ("high".into(), Some("Deep thinking".into())),
    ]
    .into();
    for (effort, label) in [("low", "Quick"), ("high", "Deep thinking")] {
        selection.thinking = effort.into();
        assert_eq!(selection.model.thinking_label(effort), label);
        let session = crate::core::session::Session::new(home.path(), &selection, String::new());
        assert_eq!(
            request(&session, &selection, provider).reasoning.as_deref(),
            Some(effort)
        );
        assert_eq!(
            summarization_request(&selection, provider, "summarize", "transcript".into(), 8192)
                .reasoning
                .as_deref(),
            Some(effort)
        );
    }
}

#[tokio::test]
async fn summary_projection_omits_agent_instructions_reasoning_and_native_state() {
    let home = configured_home();
    let (config, models) = crate::core::config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    let mut session = Session::new(
        home.path(),
        &selection,
        "FOREGROUND_INSTRUCTIONS".repeat(1000),
    );
    session.messages = vec![
        Message::user("old task".into()),
        Message {
            text: "verified progress".into(),
            reasoning: "HISTORICAL_REASONING".repeat(10000),
            calls: vec![ToolCall {
                id: "read-call".into(),
                name: "read".into(),
                arguments: r#"{"path":"a.rs"}"#.into(),
            }],
            ..Message::assistant()
        },
        Message {
            role: "tool".into(),
            tool_call_id: "read-call".into(),
            text: format!("RESULT_START{}RESULT_END", "中间数据".repeat(10000)),
            ..Message::default()
        },
        Message::user("current task".into()),
    ]
    .into();
    let request = compaction_request(&session, &selection, provider, 8192);
    let projected = format!("{:?}", request.inputs);
    assert!(!projected.contains("FOREGROUND_INSTRUCTIONS"));
    assert!(!projected.contains("HISTORICAL_REASONING"));
    for expected in [
        "old task",
        "verified progress",
        "read-call",
        "a.rs",
        "RESULT_START",
        "RESULT_END",
        "tokens truncated",
        "current task",
    ] {
        assert!(projected.contains(expected), "missing {expected}");
    }
    assert!(projected.len() < 5000);
    assert!(request.tools.is_empty());
    assert!(
        request
            .inputs
            .iter()
            .all(|input| matches!(input, Input::Instructions { .. } | Input::User(_)))
    );
}

#[tokio::test]
async fn covered_input_mutations_and_account_changes_invalidate_measurement() {
    let home = configured_home();
    let (config, models) = crate::core::config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    let mut session = Session::new(home.path(), &selection, String::new());
    session.messages.push(Message::user("x".repeat(728_000)));
    let mut usage = ContextEstimate::new(&session, &selection, provider).measurement();
    usage.prompt_tokens = 74_591;
    session.messages.push(Message {
        tokens: Some(77_115),
        context_usage: Some(usage),
        finished_at: Some(now()),
        ..Message::assistant()
    });
    assert_eq!(
        ContextEstimate::new(&session, &selection, provider).usage_source(),
        UsageSource::Measured
    );
    let mut modified = session.clone();
    modified.messages[0].text.replace_range(0..1, "y");
    assert_eq!(
        ContextEstimate::new(&modified, &selection, provider).usage_source(),
        UsageSource::Estimated
    );
    let mut other_account = provider.clone();
    other_account.api_key = Some("DIFFERENT_PRIVATE_CREDENTIAL".into());
    assert_eq!(
        ContextEstimate::new(&session, &selection, &other_account).usage_source(),
        UsageSource::Estimated
    );
    session.context_generation += 1;
    assert_eq!(
        ContextEstimate::new(&session, &selection, provider).usage_source(),
        UsageSource::Estimated
    );
}

#[tokio::test]
async fn summary_output_ceiling_reserves_context_slack_and_respects_the_model_limit() {
    use crate::core::config;
    let home = configured_home();
    let (config, models) = config::load(home.path()).await.unwrap();
    let mut selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    let session = Session::new(home.path(), &selection, String::new());
    let estimate = ContextEstimate::new(&session, &selection, provider);
    let request = summarization_request(
        &selection,
        provider,
        "summarize",
        "transcript".repeat(1000),
        8192,
    );
    let tokens =
        context_usage::request_tokens(&request, &context_source(&selection, provider)).unwrap();
    selection.model.max_tokens = 100_000;
    selection.model.context_window = 12_000;
    assert_eq!(
        estimate.output_limit(&request, &selection),
        selection.model.effective_context_window() - tokens - 4096
    );
    selection.model.context_window = 200_000;
    assert_eq!(estimate.output_limit(&request, &selection), 100_000);
    selection.model.context_window = 4096;
    // Exhausted estimated capacity must be recovered, not advertised as one token.
    assert_eq!(estimate.output_limit(&request, &selection), 0);
    selection.model.context_window = 0;
    assert_eq!(estimate.output_limit(&request, &selection), 100_000);
}

#[tokio::test]
async fn foreground_request_uses_physical_context_window_headroom_below_compaction_limit() {
    use crate::core::config;
    let home = configured_home();
    let (config, models) = config::load(home.path()).await.unwrap();
    let mut selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    selection.model.context_window = 384_000;
    selection.model.effective_context_window_percent = 90;
    selection.model.max_tokens = 384_000;
    assert_eq!(selection.model.effective_context_window(), 345_600);

    let mut session = Session::new(home.path(), &selection, String::new());
    session.messages.push(Message::user("task".into()));
    let mut usage = ContextEstimate::new(&session, &selection, provider).measurement();
    usage.prompt_tokens = 345_158;
    session.messages.push(Message {
        tokens: Some(345_433),
        calls: vec![ToolCall {
            id: "call-1".into(),
            name: "bash".into(),
            arguments: "{}".into(),
        }],
        context_usage: Some(usage),
        finished_at: Some(now()),
        ..Message::assistant()
    });
    session.messages.push(Message {
        role: "tool".into(),
        tool_call_id: "call-1".into(),
        text: "x".repeat(440),
        finished_at: Some(now()),
        ..Message::default()
    });
    let estimate = ContextEstimate::new(&session, &selection, provider);
    assert_eq!(estimate.tokens(), 345_543);
    let projected = request(&session, &selection, provider);
    assert_eq!(projected.max_output_tokens, 384_000 - 345_543);
}

#[tokio::test]
async fn encrypted_reasoning_survives_save_and_is_isolated_by_model_and_provider() {
    use crate::core::{config, session::Store};
    use std::sync::Arc;
    let home = configured_home();
    let (_, models) = config::load(home.path()).await.unwrap();
    let mut selection = models
        .select(
            &config::Config::default(),
            "deepseek",
            "deepseek-flash",
            Some("off"),
        )
        .unwrap();
    selection.provider = "openai-responses".into();
    selection.model.id = "gpt-5".into();
    let mut provider = models.providers["deepseek"].clone();
    provider.rig_provider = Some("openai".into());
    provider.api = "openai-responses".into();
    provider.api_key = Some("test-key".into());
    let requests = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let captured = requests.clone();
    let app = axum::Router::new().route("/responses", axum::routing::post(move |axum::Json(body): axum::Json<serde_json::Value>| {
        let requests = captured.clone();
        async move {
            requests.lock().await.push(body);
            let completed = json!({"type":"response.completed","response":{"id":"resp","status":"completed","output":[
                {"id":"reason","type":"reasoning","summary":[{"type":"summary_text","text":"thinking"}],"encrypted_content":"encrypted-private-state"},
                {"id":"answer","type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"answer","annotations":[]}]}
            ],"usage":{"input_tokens":20,"output_tokens":5,"total_tokens":25}}});
            ([("content-type","text/event-stream")], format!("data: {completed}\n\n"))
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    provider.base_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let mut session = Session::new(home.path(), &selection, "instructions".into());
    session.messages.push(Message::user("first".into()));
    let output = Arc::new(Mutex::new(Message::assistant()));
    let response = stream_response(
        &reqwest::Client::new(),
        &provider,
        request(&session, &selection, &provider),
        config::Config::default().agent.timeouts(),
        &CancellationToken::new(),
        |event| {
            let output = output.clone();
            async move { apply_event(&mut *output.lock().await, &event) }
        },
    )
    .await
    .unwrap();
    assert!(response.choice.iter().any(|content| {
        content
            .native_item()
            .is_some_and(|item| item["encrypted_content"] == "encrypted-private-state")
    }));
    let mut output = output.lock().await.clone();
    output.finished_at = Some(now());
    session.messages.push(output);
    let store = Store::new(home.path(), home.path());
    store.save(&session).await.unwrap();
    let mut restored = store.load(Some(&session.id)).await.unwrap().unwrap();
    let before =
        rig_backend::project(&request(&session, &selection, &provider), &provider).unwrap();
    let after =
        rig_backend::project(&request(&restored, &selection, &provider), &provider).unwrap();
    assert_eq!(
        serde_json::to_value(&before.chat_history).unwrap(),
        serde_json::to_value(&after.chat_history).unwrap(),
        "Storage must preserve exactly the Rig history used for native replay"
    );
    restored.messages.push(Message::user("continue".into()));
    for scope in ["same", "model", "provider"] {
        if scope == "model" {
            selection.model.id = "other-model".into();
        }
        if scope == "provider" {
            selection.model.id = "gpt-5".into();
            selection.provider = "other-provider".into();
        }
        stream_response(
            &reqwest::Client::new(),
            &provider,
            request(&restored, &selection, &provider),
            config::Config::default().agent.timeouts(),
            &CancellationToken::new(),
            |_| async { Ok(()) },
        )
        .await
        .unwrap();
        let requests = requests.lock().await;
        assert_eq!(
            requests
                .last()
                .unwrap()
                .to_string()
                .contains("encrypted-private-state"),
            scope == "same"
        );
    }
    server.abort();
    let _ = server.await;
}

#[test]
fn structured_tool_content_is_not_flattened_into_plain_text() {
    let output = Message {
        role: "tool".into(),
        text: "text result".into(),
        structured: Some(json!({"answer":42})),
        ..Message::default()
    };
    let projected = Input::from_message(&output);
    assert!(
        matches!(projected, Input::ToolResult { structured: Some(ref value), .. } if value["answer"] == 42)
    );
    assert!(
        crate::core::compaction::serialize_conversation(std::slice::from_ref(&output))
            .contains("42")
    );
    assert!(output.result_text().contains("42"));
}

#[test]
fn rig_rejects_calls_outside_the_actual_advertised_directory() {
    use rig_agent::run::{AgentRun, AgentRunStep, ModelTurn};
    let mut run = AgentRun::new("use tools");
    assert!(matches!(
        run.next_step().unwrap(),
        AgentRunStep::CallModel { .. }
    ));
    let response = response("{}", RigFinish::ToolCalls);
    let empty = std::collections::BTreeSet::new();
    run.model_response(ModelTurn::from_response_parts(
        &response,
        empty.clone(),
        empty,
    ))
    .unwrap();
    assert!(run.resolve_unhandled_invalid_tool_call().is_err());
}

#[tokio::test]
async fn thinking_level_changes_keep_the_measured_context_calibration() {
    use crate::core::config;
    let home = configured_home();
    let (_, models) = config::load(home.path()).await.unwrap();
    let config = config::Config::default();
    let low = models
        .select(&config, "deepseek", "deepseek-flash", Some("low"))
        .unwrap();
    let high = models
        .select(&config, "deepseek", "deepseek-flash", Some("high"))
        .unwrap();
    let provider = &models.providers["deepseek"];
    let mut session = Session::new(home.path(), &low, String::new());
    session.messages.push(Message::user("code".repeat(10_000)));
    let mut usage = ContextEstimate::new(&session, &low, provider).measurement();
    // A provider-measured sample at four input bytes per token, unlike the
    // three-bytes-per-token fallback the estimate uses without calibration.
    usage.prompt_tokens = usage.input_bytes / 4;
    session.messages.push(Message {
        text: "answer".into(),
        context_usage: Some(usage),
        finished_at: Some(now()),
        ..Message::assistant()
    });
    let measured = ContextEstimate::new(&session, &low, provider);
    assert!(
        measured.tokens() * 3 < measured.measurement().input_bytes,
        "the measured rate applies, not the bytes/3 fallback"
    );
    assert_eq!(
        ContextEstimate::new(&session, &high, provider).tokens(),
        measured.tokens(),
        "thinking is output-side; a thinking-only change keeps the measurement"
    );
}

#[tokio::test]
async fn image_capability_change_without_image_history_keeps_measured_calibration() {
    use crate::core::config;
    let home = configured_home();
    let (_, models) = config::load(home.path()).await.unwrap();
    let config = config::Config::default();
    let mut text_only = models.default_selection(&config).unwrap();
    text_only.model.input = vec!["text".into()];
    let provider = &models.providers[&text_only.provider];
    let mut session = Session::new(home.path(), &text_only, String::new());
    session
        .messages
        .push(Message::user("ordinary text history".repeat(1000)));
    let mut usage = ContextEstimate::new(&session, &text_only, provider).measurement();
    usage.prompt_tokens = usage.input_bytes / 4;
    session.messages.push(Message {
        text: "answer".into(),
        context_usage: Some(usage),
        finished_at: Some(now()),
        ..Message::assistant()
    });
    let mut image_capable = text_only.clone();
    image_capable.model.input = vec!["text".into(), "image".into()];
    assert_eq!(
        ContextEstimate::new(&session, &image_capable, provider).usage_source(),
        UsageSource::Measured,
        "adding image capability without image content must keep the measured sample"
    );
}

#[tokio::test]
async fn image_capability_change_with_image_history_invalidates_measurement() {
    use crate::core::config;
    let home = configured_home();
    let (_, models) = config::load(home.path()).await.unwrap();
    let config = config::Config::default();
    let mut image_capable = models.default_selection(&config).unwrap();
    image_capable.model.input = vec!["text".into(), "image".into()];
    let provider = &models.providers[&image_capable.provider];
    let mut session = Session::new(home.path(), &image_capable, String::new());
    let mut user = Message::user("inspect the image".into());
    user.images = vec![json!({"image_url":{"url":"data:image/png;base64,iVBORw0KGgo="}})];
    session.messages.push(user);
    let mut usage = ContextEstimate::new(&session, &image_capable, provider).measurement();
    usage.prompt_tokens = usage.input_bytes / 4;
    session.messages.push(Message {
        text: "answer".into(),
        context_usage: Some(usage),
        finished_at: Some(now()),
        ..Message::assistant()
    });
    let mut text_only = image_capable.clone();
    text_only.model.input = vec!["text".into()];
    assert_eq!(
        ContextEstimate::new(&session, &text_only, provider).usage_source(),
        UsageSource::Estimated,
        "removing image input changes the projected history and must invalidate the sample"
    );
}

#[tokio::test]
async fn context_usage_anchors_to_server_total_not_encrypted_replay_bytes() {
    use crate::core::config;
    let home = configured_home();
    let (config, models) = config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    let mut session = Session::new(home.path(), &selection, String::new());
    session.messages.push(Message::user("code".repeat(182_000)));
    let mut usage = ContextEstimate::new(&session, &selection, provider).measurement();
    usage.prompt_tokens = 74_591;
    assert!(usage.input_bytes > usage.prompt_tokens * 8);
    session.messages.push(Message {
        tokens: Some(77_115),
        context_usage: Some(usage),
        provider_state: Some(ProviderState {
            format_version: 1,
            protocol: provider.api.clone(),
            model: selection.model.id.clone(),
            source: rig_backend::source(provider, &selection.provider),
            items: vec![json!({"encrypted_content":"x".repeat(400_000)})],
        }),
        finished_at: Some(now()),
        ..Message::assistant()
    });
    let measured = ContextEstimate::new(&session, &selection, provider);
    assert_eq!(measured.tokens(), 77_115);
    assert!(measured.measurement().input_bytes > 1_000_000);
    // Auxiliary requests also retain the real calibration beyond 8 bytes/token.
    assert_eq!(measured.usage_source(), UsageSource::Measured);
    session.messages.push(Message {
        role: "tool".into(),
        text: "x".repeat(28),
        ..Message::default()
    });
    assert_eq!(
        ContextEstimate::new(&session, &selection, provider).tokens(),
        77_122
    );
    session.messages.push(Message::user("continue".into()));
    assert_eq!(
        ContextEstimate::new(&session, &selection, provider).tokens(),
        77_124
    );

    // Model changes invalidate the sample; ciphertext cannot cross model scopes.
    let mut other = selection.clone();
    other.model.id = "other-model".into();
    assert!(
        ContextEstimate::new(&session, &other, provider)
            .measured_tokens
            .is_none()
    );
    // A context rewrite must not reuse an earlier server total either.
    session.summary = "new checkpoint".into();
    assert!(
        ContextEstimate::new(&session, &selection, provider)
            .measured_tokens
            .is_none()
    );
}

#[tokio::test]
async fn context_usage_counts_unmeasured_tail_and_does_not_cross_compaction() {
    use crate::core::config;
    let home = configured_home();
    let (config, models) = config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    let mut session = Session::new(home.path(), &selection, String::new());
    session.messages.push(Message::user("start".into()));
    let mut usage = ContextEstimate::new(&session, &selection, provider).measurement();
    usage.prompt_tokens = 100;
    session.messages.push(Message {
        tokens: Some(120),
        context_usage: Some(usage),
        finished_at: Some(now()),
        ..Message::assistant()
    });
    session.messages.push(Message {
        role: "tool".into(),
        text: "x".repeat(400),
        structured: Some(json!({"data":"xxxx"})),
        ..Message::default()
    });
    assert_eq!(
        ContextEstimate::new(&session, &selection, provider).tokens(),
        224
    );
    // A reply without usage does not erase the last usable measurement: only
    // its visible content and calls are estimated, not opaque replay metadata.
    session.messages.push(Message {
        text: "xxxx".into(),
        reasoning: "xxxx".into(),
        calls: vec![crate::core::session::ToolCall {
            id: "transport-id".repeat(1000),
            name: "bash".into(),
            arguments: "xxxx".into(),
        }],
        finished_at: Some(now()),
        ..Message::assistant()
    });
    assert_eq!(
        ContextEstimate::new(&session, &selection, provider).tokens(),
        228
    );
    let mut notice =
        crate::core::session::item(crate::protocol::ItemKind::Notice, "compacted".into());
    notice.status = Some("compacted".into());
    session.notices.push((session.messages.len(), notice));
    assert!(
        ContextEstimate::new(&session, &selection, provider)
            .measured_tokens
            .is_none()
    );
}

#[test]
fn the_thinking_clock_starts_when_thinking_content_returns() {
    let mut message = Message::assistant();
    assert_eq!(message.reasoning_started_at, None);
    apply_event(&mut message, &StreamEvent::Reasoning(String::new())).unwrap();
    assert_eq!(
        message.reasoning_started_at, None,
        "an empty chunk is not thinking yet"
    );
    apply_event(&mut message, &StreamEvent::Reasoning("hmm".into())).unwrap();
    let started = message
        .reasoning_started_at
        .expect("the first thinking chunk starts the clock");
    assert!(started >= message.started_at);
    apply_event(&mut message, &StreamEvent::Reasoning(" more".into())).unwrap();
    assert_eq!(
        message.reasoning_started_at,
        Some(started),
        "later chunks never restart the clock"
    );
    apply_event(&mut message, &StreamEvent::Text("answer".into())).unwrap();
    assert!(
        message.reasoning_finished_at.unwrap() >= started,
        "thinking ends when the reply starts"
    );
}

#[test]
fn fold_only_thinking_records_no_thinking_clock() {
    let mut message = Message::assistant();
    apply_event(&mut message, &StreamEvent::Reasoning(String::new())).unwrap();
    apply_event(
        &mut message,
        &StreamEvent::Content {
            text: "answer".into(),
            reasoning: "thought".into(),
        },
    )
    .unwrap();
    assert_eq!(message.reasoning, "thought");
    assert_eq!(
        message.reasoning_started_at, None,
        "thinking that only returns in the final fold cannot be timed, so it records no clock"
    );
}

#[tokio::test]
async fn system_prompt_environment_survives_instruction_updates_and_projection() {
    let home = configured_home();
    let (config, models) = crate::core::config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    let mut session = Session::new(
        home.path(),
        &selection,
        "Original workspace instructions".into(),
    );
    session.messages.push(Message::user("hello".into()));
    assert!(session.sync_instructions("Updated workspace instructions".into()));

    let request = projection(&session, &selection, provider, 8192);
    let prompts: Vec<_> = request
        .inputs
        .iter()
        .filter_map(|input| match input {
            Input::Instructions { text, .. } if !text.is_empty() => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(prompts.len(), 2);
    for prompt in &prompts {
        assert!(prompt.contains(environment::prompt()));
        assert_eq!(prompt.matches("## Runtime environment").count(), 1);
        assert!(prompt.contains(&format!(
            "Use read, write, edit, and {} to inspect files, make changes, and run commands",
            crate::core::tools::SHELL_TOOL
        )));
    }
    assert!(prompts[0].contains("Original workspace instructions"));
    assert!(prompts[1].contains("System instructions updated"));
    assert!(prompts[1].contains("Updated workspace instructions"));
}

#[tokio::test]
async fn system_prompt_and_projection_include_workspace_and_tool_guidance() {
    let home = configured_home();
    let (config, models) = crate::core::config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    let session = Session::new(home.path(), &selection, "Custom base instructions".into());
    let prompt = system_prompt(&session, 0);
    assert!(prompt.contains(&session.cwd));
    assert!(prompt.contains(&format!(
        "Use read, write, edit, and {} to inspect files",
        crate::core::tools::SHELL_TOOL
    )));
    assert!(prompt.contains("[Available MCP tools changed]"));
    assert!(prompt.contains("[Available skills changed]"));
    assert!(prompt.contains(environment::prompt()));
    assert!(prompt.contains("Custom base instructions"));
    let req = projection(&session, &selection, provider, 8192);
    assert!(
        matches!(req.inputs.first(), Some(Input::Instructions { text, .. }) if text == &prompt)
    );
}

#[tokio::test]
async fn permission_modes_are_described_without_the_active_mode() {
    let home = configured_home();
    let (config, models) = crate::core::config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let session = Session::new(home.path(), &selection, "rules".into());
    let prompt = system_prompt(&session, 0);
    assert!(prompt.contains("## Permission modes"));
    for mode in [
        crate::core::PermissionMode::WorkspaceWrite,
        crate::core::PermissionMode::FullAccess,
    ] {
        assert!(prompt.contains(mode.as_str()));
        assert!(prompt.contains(mode.description()));
    }
    assert!(
        !prompt.contains("Active permission mode:"),
        "the static prompt must not select the current mode"
    );
}

#[tokio::test]
async fn the_write_sandbox_section_is_static_and_allows_tmp() {
    let home = configured_home();
    let (config, models) = crate::core::config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let session = Session::new(home.path(), &selection, "rules".into());
    let prompt = system_prompt(&session, 0);
    assert!(prompt.contains("## Write sandbox"));
    assert!(prompt.contains("`/tmp`"));
    assert!(!prompt.contains("`$TMPDIR`"));
    assert!(prompt.contains("A denied write is final for that path"));
}

#[tokio::test]
async fn permission_notices_precede_the_first_user_and_append_later_changes() {
    let home = configured_home();
    let (config, models) = crate::core::config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    let mut session = Session::new(home.path(), &selection, "rules".into());
    assert_eq!(
        session.sync_runtime_context(RuntimeContextUpdate::state(
            RuntimeContextSource::PermissionMode,
            "workspace_write",
            PermissionMode::WorkspaceWrite.notice(),
        )),
        Some(0)
    );
    session.messages.push(Message::user("hello".into()));
    assert_eq!(
        session.sync_runtime_context(RuntimeContextUpdate::state(
            RuntimeContextSource::PermissionMode,
            "full_access",
            PermissionMode::FullAccess.change_notice(PermissionMode::WorkspaceWrite),
        )),
        Some(1)
    );

    let request = projection(&session, &selection, provider, 8192);
    let users: Vec<_> = request
        .inputs
        .iter()
        .filter_map(|input| match input {
            Input::User(parts) => Some(
                parts
                    .iter()
                    .filter_map(|part| match part {
                        Content::Text(text) => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<String>(),
            ),
            _ => None,
        })
        .collect();
    assert_eq!(users.len(), 3);
    assert!(users[0].contains("Active permission mode: `workspace_write`"));
    assert_eq!(users[1], "hello");
    assert!(users[2].contains("changed from `workspace_write` to `full_access`"));
}

fn instructions_texts(request: &CompletionRequest) -> Vec<String> {
    request
        .inputs
        .iter()
        .filter_map(|input| match input {
            Input::Instructions { text, .. } if !text.is_empty() => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn user_texts(request: &CompletionRequest) -> Vec<String> {
    request
        .inputs
        .iter()
        .filter_map(|input| match input {
            Input::User(parts) => Some(
                parts
                    .iter()
                    .filter_map(|part| match part {
                        Content::Text(text) => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<String>(),
            ),
            _ => None,
        })
        .collect()
}

/// The appended tool-catalog notices, in request order.
fn catalog_notices(request: &CompletionRequest) -> Vec<String> {
    user_texts(request)
        .into_iter()
        .filter(|text| text.starts_with("[Available MCP tools changed]"))
        .collect()
}

fn skills_notices(request: &CompletionRequest) -> Vec<String> {
    user_texts(request)
        .into_iter()
        .filter(|text| text.starts_with("[Available skills changed]"))
        .collect()
}

#[tokio::test]
async fn tool_catalog_changes_append_notices_and_keep_the_prompt_frozen() {
    let home = configured_home();
    let (config, models) = crate::core::config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    let mut session = Session::new(home.path(), &selection, "rules".into());
    session
        .messages
        .push(Message::user("ordinary history".into()));
    let before = projection(&session, &selection, provider, 8192);
    let before_inputs = serde_json::to_value(&before.inputs).unwrap();
    let before_prompt = instructions_texts(&before);

    let mut tools = session.current_tools();
    tools.extend(crate::core::web::definitions());
    assert!(session.sync_tools(tools));
    let added = projection(&session, &selection, provider, 8192);
    assert_eq!(
        instructions_texts(&added),
        before_prompt,
        "adding tools must not rewrite the system prompt"
    );
    assert_eq!(
        serde_json::to_value(&added.inputs[..before.inputs.len()]).unwrap(),
        before_inputs,
        "adding tools must only append to the request"
    );
    let appended = catalog_notices(&added);
    assert_eq!(appended.len(), 1);
    assert!(appended[0].contains("addTool: web_search"), "{appended:?}");
    assert!(appended[0].contains("addTool: web_fetch"), "{appended:?}");
    assert!(
        added
            .current_tools()
            .iter()
            .any(|tool| tool.name == "web_search")
    );

    session
        .messages
        .push(Message::user("remove them again".into()));
    let mut tools = session.current_tools();
    tools.retain(|tool| !crate::core::web::is_tool(&tool.name));
    assert!(session.sync_tools(tools));
    let removed = projection(&session, &selection, provider, 8192);
    assert_eq!(instructions_texts(&removed), before_prompt);
    let appended = catalog_notices(&removed);
    assert_eq!(appended.len(), 2, "{appended:?}");
    assert!(
        appended[1].contains("removeTool: web_search"),
        "{appended:?}"
    );
    assert!(
        !removed
            .current_tools()
            .iter()
            .any(|tool| tool.name == "web_search")
    );

    // Multiple tool transitions at the same unacted boundary collapse to their
    // net difference: an added-then-removed tool is not announced as added, and
    // a tool redefined twice at the same boundary is announced once.
    session
        .messages
        .push(Message::user("coalesce same-boundary edits".into()));
    let baseline = session.current_tools();
    let mut with_web = baseline.clone();
    with_web.extend(crate::core::web::definitions());
    assert!(session.sync_tools(with_web.clone()));
    with_web
        .iter_mut()
        .find(|tool| tool.name == "web_search")
        .unwrap()
        .description = "Intermediate search description".into();
    assert!(session.sync_tools(with_web.clone()));
    with_web.retain(|tool| tool.name != "web_fetch");
    with_web
        .iter_mut()
        .find(|tool| tool.name == "web_search")
        .unwrap()
        .description = "Final search description".into();
    assert!(session.sync_tools(with_web));
    let collapsed = projection(&session, &selection, provider, 8192);
    let appended = catalog_notices(&collapsed);
    assert_eq!(appended.len(), 3, "{appended:?}");
    assert_eq!(appended[2].matches("web_search").count(), 1, "{appended:?}");
    assert!(
        appended[2].contains("addTool: web_search — Final search description"),
        "{appended:?}"
    );
    assert!(
        !appended[2].contains("web_fetch"),
        "a tool added and removed at the same boundary must produce no delta line: {appended:?}"
    );
    assert!(session.sync_tools(baseline));
    assert_eq!(
        catalog_notices(&projection(&session, &selection, provider, 8192)).len(),
        2,
        "reverting back to the boundary baseline must emit no notice"
    );

    // A server directory change is announced the same way: an added server is
    // discoverable through its notice, and the prompt keeps the session state.
    session
        .messages
        .push(Message::user("share the server".into()));
    session.sync_mcp_catalog(vec![crate::core::mcp::PromptServer {
        name: "alpha".into(),
        description: Some("Web search".into()),
    }]);
    let enabled = projection(&session, &selection, provider, 8192);
    assert_eq!(instructions_texts(&enabled), before_prompt);
    let appended = catalog_notices(&enabled);
    assert_eq!(appended.len(), 3, "{appended:?}");
    assert!(
        appended[2].contains("addMcpServer: alpha — Web search"),
        "{appended:?}"
    );
    assert!(
        appended[2].contains("discover with mcp({\"server\":\"alpha\"})"),
        "{appended:?}"
    );

    // Updating a server's description announces the updated metadata without a removal.
    session
        .messages
        .push(Message::user("update server description".into()));
    session.sync_mcp_catalog(vec![crate::core::mcp::PromptServer {
        name: "alpha".into(),
        description: Some("Updated web search".into()),
    }]);
    let redescribed = projection(&session, &selection, provider, 8192);
    let appended = catalog_notices(&redescribed);
    assert_eq!(appended.len(), 4, "{appended:?}");
    assert!(
        appended[3].contains("addMcpServer: alpha — Updated web search"),
        "{appended:?}"
    );
    assert!(
        !appended[3].contains("removeMcpServer: alpha"),
        "{appended:?}"
    );

    session
        .messages
        .push(Message::user("hide the server".into()));
    session.sync_mcp_catalog(vec![]);
    let disabled = projection(&session, &selection, provider, 8192);
    assert_eq!(instructions_texts(&disabled), before_prompt);
    let appended = catalog_notices(&disabled);
    assert_eq!(appended.len(), 5, "{appended:?}");
    assert!(
        appended[4].contains("removeMcpServer: alpha"),
        "{appended:?}"
    );
    // The original request prefix stays byte-identical, so the provider cache
    // above the appended notice remains valid.
    assert_eq!(
        serde_json::to_value(&disabled.inputs[..before.inputs.len()]).unwrap(),
        before_inputs
    );
}

#[tokio::test]
async fn initial_mcp_and_skills_directories_are_plain_user_messages_not_system_prompt() {
    let home = configured_home();
    let (config, models) = crate::core::config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    let mut session = Session::new(home.path(), &selection, "rules".into());
    session.sync_mcp_catalog(vec![crate::core::mcp::PromptServer {
        name: "alpha".into(),
        description: Some("Web search".into()),
    }]);
    session.sync_skills(vec![crate::core::skills::PromptSkill {
        name: "pdf-tools".into(),
        description: "Extract PDF text".into(),
        location: "/skills/pdf-tools/SKILL.md".into(),
    }]);
    session.sync_runtime_context(RuntimeContextUpdate::state(
        RuntimeContextSource::PermissionMode,
        "workspace_write",
        PermissionMode::WorkspaceWrite.notice(),
    ));
    session.messages.push(Message::user("hello".into()));

    let prompt = system_prompt(&session, 0);
    assert!(!prompt.contains("## Available MCP servers"));
    assert!(!prompt.contains("## Available skills"));
    assert!(!prompt.contains("Web search"));
    assert!(!prompt.contains("Extract PDF text"));

    let request = projection(&session, &selection, provider, 8192);
    let users = user_texts(&request);
    assert_eq!(users.len(), 4);
    assert!(users[0].starts_with("## Available MCP servers\n\n"));
    assert!(users[0].contains("Web search"));
    assert!(users[1].starts_with("## Available skills\n\n"));
    assert!(users[1].contains("Extract PDF text"));
    assert!(users[2].contains("Active permission mode: `workspace_write`"));
    assert_eq!(users[3], "hello");

    let summary_req = compaction_request(&session, &selection, provider, 8192);
    let summary_text = user_texts(&summary_req).join("\n");
    assert!(!summary_text.contains("## Available MCP servers"));
    assert!(!summary_text.contains("## Available skills"));
}

#[tokio::test]
async fn skill_catalog_changes_append_user_deltas_and_keep_the_prompt_frozen() {
    let home = configured_home();
    let (config, models) = crate::core::config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    let mut session = Session::new(home.path(), &selection, "rules".into());
    session.sync_skills(vec![crate::core::skills::PromptSkill {
        name: "alpha".into(),
        description: "Initial alpha".into(),
        location: "/skills/alpha/SKILL.md".into(),
    }]);
    session
        .messages
        .push(Message::user("ordinary history".into()));
    let before = projection(&session, &selection, provider, 8192);
    let before_inputs = serde_json::to_value(&before.inputs).unwrap();
    let before_prompt = instructions_texts(&before);

    assert!(session.sync_skills(vec![
        crate::core::skills::PromptSkill {
            name: "alpha".into(),
            description: "Updated alpha".into(),
            location: "/skills/alpha/SKILL.md".into(),
        },
        crate::core::skills::PromptSkill {
            name: "beta".into(),
            description: "New beta".into(),
            location: "/skills/beta/SKILL.md".into(),
        },
    ]));
    let updated = projection(&session, &selection, provider, 8192);
    assert_eq!(instructions_texts(&updated), before_prompt);
    assert_eq!(
        serde_json::to_value(&updated.inputs[..before.inputs.len()]).unwrap(),
        before_inputs
    );
    let notices = skills_notices(&updated);
    assert_eq!(notices.len(), 1);
    assert!(!notices[0].contains("not a user request"), "{notices:?}");
    assert!(
        notices[0].contains("updateSkill: alpha — Updated alpha"),
        "{notices:?}"
    );
    assert!(
        notices[0].contains("addSkill: beta — New beta"),
        "{notices:?}"
    );

    session.messages.push(Message::user("remove alpha".into()));
    assert!(session.sync_skills(vec![crate::core::skills::PromptSkill {
        name: "beta".into(),
        description: "New beta".into(),
        location: "/skills/beta/SKILL.md".into(),
    }]));
    let removed = projection(&session, &selection, provider, 8192);
    assert_eq!(instructions_texts(&removed), before_prompt);
    assert_eq!(
        serde_json::to_value(&removed.inputs[..before.inputs.len()]).unwrap(),
        before_inputs
    );
    let notices = skills_notices(&removed);
    assert_eq!(notices.len(), 2);
    assert!(notices[1].contains("removeSkill: alpha"), "{notices:?}");

    // Advancing first_kept to 2 after compaction drops the earlier deltas and
    // emits the live skill directory as of boundary 2.
    session.messages.push(Message::user("after removal".into()));
    session.summary = "Compacted earlier turns".into();
    session.first_kept = 2;
    let compacted = projection(&session, &selection, provider, 8192);
    let users = user_texts(&compacted);
    assert!(users[0].contains("Compacted earlier turns"));
    assert!(users[1].starts_with("## Available skills\n\n"));
    assert!(users[1].contains("New beta"));
    assert!(!users[1].contains("alpha"));
    assert_eq!(users[2], "after removal");
    assert!(skills_notices(&compacted).is_empty());
}

#[tokio::test]
async fn ignored_legacy_context_changes_leave_projection_unchanged() {
    let home = configured_home();
    let (config, models) = crate::core::config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    let mut session = Session::new(home.path(), &selection, "rules".into());
    session
        .messages
        .push(Message::user("ordinary history".into()));
    let before = projection(&session, &selection, provider, 8192);
    session.context_changes.push(
        serde_json::from_value(json!({
            "at":1, "collaboration":{"payload":"retired context"}
        }))
        .unwrap(),
    );
    let after = projection(&session, &selection, provider, 8192);
    assert_eq!(
        serde_json::to_value(&after.inputs).unwrap(),
        serde_json::to_value(&before.inputs).unwrap()
    );
}
