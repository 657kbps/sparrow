use super::*;
use std::time::Duration;

#[test]
fn worktree_context_survives_protocol_fallbacks_and_instruction_updates() {
    let models: super::super::config::Models =
        serde_json::from_str(include_str!("../../assets/models.example.json")).unwrap();
    let mut provider = models.providers["deepseek"].clone();
    let mut selection = Selection {
        provider: "deepseek".into(),
        model: provider.models[0].clone(),
        thinking: "off".into(),
    };
    provider.compat = Default::default();
    selection.model.compat = Default::default();
    let mut session = Session::new(
        std::path::Path::new("/original"),
        &selection,
        "old rules".into(),
    );
    session.messages.push(Message::user("first task".into()));
    session.cwd = "/task-worktree".into();
    session.git_branch = Some("modify-title-style".into());
    session
        .workspace_changes
        .push(super::super::session::WorkspaceChange {
            at: session.messages.len(),
            from: "/original".into(),
            to: session.cwd.clone(),
            baseline: "baseline-commit".into(),
        });
    session.sync_instructions("worktree rules".into());
    session.messages.push(Message::user("second task".into()));
    session.sync_instructions("reloaded rules".into());
    for api in ["openai-completions", "openai-responses"] {
        provider.api = api.into();
        for mid in [false, true] {
            selection.model.compat.supports_mid_convo_system_messages = Some(mid);
            let request = request(&session, &selection, &provider);
            let latest = request.instructions();
            for required in [
                "You are a coding assistant",
                "reloaded rules",
                "Do not assume",
                "baseline-commit",
                "modify-title-style",
                "/task-worktree",
            ] {
                assert!(latest.contains(required), "{api}, mid={mid}: {required}");
            }
            let body = protocol::prepare(&provider, &request).unwrap().request.body;
            let encoded = body.to_string();
            assert!(encoded.contains("reloaded rules"));
            assert!(encoded.contains("Do not assume"));
            assert!(encoded.contains("baseline-commit"));
            let branch = branch_request("quoted task", None, &selection, &provider);
            assert!(branch.tools.is_empty());
            let body = protocol::prepare(&provider, &branch).unwrap().request.body;
            let encoded = body.to_string();
            assert!(encoded.contains("Generate a git branch name"));
            assert!(encoded.contains("<requirement>\\nquoted task\\n</requirement>"));
            assert!(!encoded.contains("worktree rules"));
            let retry = branch_request(
                "quoted task",
                Some((
                    "previous answer",
                    "Branch model must return 2–3 English words, at most 64 characters",
                )),
                &selection,
                &provider,
            );
            assert!(retry.tools.is_empty());
            let body = protocol::prepare(&provider, &retry).unwrap().request.body;
            let encoded = body.to_string();
            assert!(encoded.contains("previous answer"));
            assert!(encoded.contains("2–3 English words"));
            assert!(encoded.contains("A previous answer was rejected"));
            assert!(encoded.contains("<previous_output>"));
            assert!(encoded.contains("<previous_output>\\nprevious answer\\n</previous_output>"));
            assert!(encoded.contains("<rejection>"));
            assert!(!encoded.contains("worktree rules"));
        }
    }
}

#[test]
fn summary_requests_share_compatibility_thinking_and_token_limits() {
    let models: super::super::config::Models =
        serde_json::from_str(include_str!("../../assets/models.example.json")).unwrap();
    let mut provider = models.providers["deepseek"].clone();
    provider.compat.supports_developer_role = Some(true);
    provider.compat.supports_store = Some(true);
    provider.compat.supports_usage_in_streaming = Some(true);
    let mut selection = Selection {
        provider: "deepseek".into(),
        model: provider.models[0].clone(),
        thinking: "off".into(),
    };
    selection.model.compat = Default::default();
    selection
        .model
        .thinking_level_map
        .insert("focused".into(), "xhigh".into());
    for format in ["openai", "deepseek", "qwen", "qwen-chat-template"] {
        selection.model.compat.thinking_format = Some(format.into());
        for thinking in ["off", "focused"] {
            selection.thinking = thinking.into();
            let body =
                encoded_summary_request("old summary", "quoted transcript", &selection, &provider);
            assert_eq!(body["model"], selection.model.id);
            assert_eq!(body["messages"][0]["role"], "developer");
            assert_eq!(body["store"], false);
            assert_eq!(body["stream_options"]["include_usage"], true);
            assert_eq!(body["max_completion_tokens"], 4096);
            assert!(body.get("tools").is_none());
            assert!(
                body["messages"][1]["content"]
                    .as_str()
                    .unwrap()
                    .contains("old summary\n\nTranscript:\nquoted transcript")
            );
            match format {
                "openai" => assert_eq!(
                    body["reasoning_effort"],
                    if thinking == "off" { "none" } else { "xhigh" }
                ),
                "deepseek" => {
                    assert_eq!(
                        body["thinking"]["type"],
                        if thinking == "off" {
                            "disabled"
                        } else {
                            "enabled"
                        }
                    );
                    if thinking == "off" {
                        assert!(body.get("reasoning_effort").is_none());
                    } else {
                        assert_eq!(body["reasoning_effort"], "max");
                    }
                }
                "qwen" => assert_eq!(body["enable_thinking"], thinking != "off"),
                "qwen-chat-template" => assert_eq!(
                    body["chat_template_kwargs"]["enable_thinking"],
                    thinking != "off"
                ),
                _ => unreachable!(),
            }
        }
    }
    selection.model.compat.supports_developer_role = Some(false);
    selection.model.compat.supports_store = Some(false);
    selection.model.compat.supports_usage_in_streaming = Some(false);
    selection.model.compat.max_tokens_field = Some("max_tokens".into());
    for (context, max_tokens, expected) in [(100000, 12, 12), (800, 600, 200)] {
        selection.model.context_window = context;
        selection.model.max_tokens = max_tokens;
        let body = encoded_summary_request("", "transcript", &selection, &provider);
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["max_tokens"], expected);
        for field in ["tools", "store", "stream_options", "max_completion_tokens"] {
            assert!(body.get(field).is_none(), "{field}");
        }
    }
}
#[test]
fn title_requests_honor_provider_compatibility_without_tools_or_reasoning_history() {
    let models: super::super::config::Models =
        serde_json::from_str(include_str!("../../assets/models.example.json")).unwrap();
    let provider = &models.providers["deepseek"];
    let mut selection = Selection {
        provider: "deepseek".into(),
        model: provider.models[0].clone(),
        thinking: "off".into(),
    };
    selection
        .model
        .thinking_level_map
        .insert("off".into(), "high".into());
    let body = encoded_title_request("user", &selection, provider);
    assert_eq!(body["thinking"]["type"], "disabled");
    assert!(body.get("reasoning_effort").is_none());
    assert_eq!(body["max_tokens"], 256);
    assert!(body.get("max_completion_tokens").is_none());
    assert!(body.get("tools").is_none());
    assert!(body.get("store").is_none());
    assert!(!body.to_string().contains("reasoning_content"));
    assert_eq!(body["messages"][0]["role"], "system");
    assert_eq!(body["messages"].as_array().unwrap().len(), 2);
    let title_instructions = body["messages"][0]["content"].as_str().unwrap();
    assert!(title_instructions.starts_with("You are an automated session title generator."));
    assert!(title_instructions.contains("Strictly between 2 and 15 words"));
    assert!(title_instructions.contains("General Inquiry"));
    assert_eq!(
        body["messages"][1]["content"],
        "<user_message>\nuser\n</user_message>"
    );
    selection.thinking = "medium".into();
    let body = encoded_title_request("user", &selection, provider);
    assert_eq!(body["thinking"]["type"], "enabled");
    assert_eq!(body["reasoning_effort"], "high");
    assert_eq!(body["max_tokens"], 1024);
    selection.model.compat.supports_developer_role = Some(true);
    selection.model.max_tokens = 12;
    assert_eq!(
        encoded_title_request("user", &selection, provider)["max_tokens"],
        12
    );
    assert_eq!(
        encoded_title_request("user", &selection, provider)["messages"][0]["role"],
        "developer"
    );
}

#[tokio::test]
async fn reads_fragmented_utf8_sse_and_nonstream_json() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let message = json!({"choices":[{"delta":{"content":"中文🦀"},"finish_reason":"stop"}],"usage":{"total_tokens":42}});
    let event = format!("data: {message}\r\n\r\ndata: [DONE]\r\n\r\n");
    let chunks: Vec<_> = event
        .as_bytes()
        .chunks(2)
        .map(|bytes| bytes.to_vec())
        .collect();
    let app = axum::Router::new().route(
        "/chat/completions",
        axum::routing::post(move || {
            let chunks = chunks.clone();
            async move {
                (
                    [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                    axum::body::Body::from_stream(futures_util::stream::iter(
                        chunks.into_iter().map(Ok::<_, std::io::Error>),
                    )),
                )
            }
        }),
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let provider = Provider {
        api: "openai-completions".into(),
        base_url: url,
        api_key: None,
        compat: Default::default(),
        models: vec![],
    };
    let buffer = std::sync::Arc::new(tokio::sync::Mutex::new(Message::assistant()));
    stream(
        &reqwest::Client::new(),
        &provider,
        empty_request(),
        Timeouts::new(Duration::from_secs(2)),
        &CancellationToken::new(),
        |chunk| {
            let buffer = buffer.clone();
            async move { apply_event(&mut *buffer.lock().await, &chunk) }
        },
    )
    .await
    .unwrap();
    assert_eq!(buffer.lock().await.text, "中文🦀");
    assert_eq!(buffer.lock().await.tokens, Some(42));
    server.abort();
    let _ = server.await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut provider = provider;
    provider.base_url = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new().route("/chat/completions",axum::routing::post(|| async { axum::Json(json!({"choices":[{"message":{"content":"json reply"},"finish_reason":"stop"}],"usage":{"total_tokens":43}})) }));
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let buffer = std::sync::Arc::new(tokio::sync::Mutex::new(Message::assistant()));
    stream(
        &reqwest::Client::new(),
        &provider,
        empty_request(),
        Timeouts::new(Duration::from_secs(2)),
        &CancellationToken::new(),
        |chunk| {
            let buffer = buffer.clone();
            async move { apply_event(&mut *buffer.lock().await, &chunk) }
        },
    )
    .await
    .unwrap();
    assert_eq!(buffer.lock().await.text, "json reply");
    assert_eq!(buffer.lock().await.tokens, Some(43));
    server.abort();
    let _ = server.await;
}
#[tokio::test]
async fn compatibility_and_off_thinking_are_explicit() {
    let home = tempfile::tempdir().unwrap();
    let (config, models) = crate::core::config::load(home.path()).await.unwrap();
    let mut selection = models.default_selection(&config).unwrap();
    let mut session = Session::new(home.path(), &selection, String::new());
    session.messages.push(Message::user("hello".into()));
    let provider = &models.providers[&selection.provider];
    let body = encoded_request(&session, &selection, provider);
    assert_eq!(body["thinking"]["type"], "disabled");
    assert!(body["max_tokens"].as_u64().unwrap() < selection.model.context_window);
    assert!(body.get("store").is_none());
    selection.model.compat.thinking_format = Some("openai".into());
    assert_eq!(
        encoded_request(&session, &selection, provider)["reasoning_effort"],
        "none"
    );
    selection.model.compat.thinking_format = Some("qwen".into());
    assert_eq!(
        encoded_request(&session, &selection, provider)["enable_thinking"],
        false
    );
}
#[test]
fn thinking_finishes_when_tool_arguments_start_or_generation_finishes() {
    for event in [
        StreamEvent::ToolCall {
            index: 0,
            id: "call".into(),
            name: "edit".into(),
            arguments: "{\"path\":".into(),
        },
        StreamEvent::Finish(FinishReason::Stop),
    ] {
        let mut message = Message::assistant();
        apply_event(&mut message, &StreamEvent::Reasoning("thinking".into())).unwrap();
        // Empty completion snapshots must not end an ongoing reasoning phase.
        apply_event(&mut message, &StreamEvent::Text(String::new())).unwrap();
        assert!(message.reasoning_finished_at.is_none());
        apply_event(&mut message, &event).unwrap();
        let finished = message.reasoning_finished_at.unwrap();
        apply_event(&mut message, &event).unwrap();
        assert_eq!(message.reasoning_finished_at, Some(finished));
        assert!(message.finished_at.is_none());
    }
}

#[test]
fn merges_fragmented_tools_and_preserves_usage() {
    let mut message = Message::assistant();
    apply_chat_payload(&mut message,&json!({"choices":[{"delta":{"reasoning_content":"think","tool_calls":[{"index":0,"id":"call","function":{"name":"bash","arguments":"{\"command\":"}}]}}]})).unwrap();
    apply_chat_payload(&mut message,&json!({"choices":[{"delta":{"content":"answer","tool_calls":[{"index":0,"function":{"arguments":"\"pwd\"}"}}]}}],"usage":{"prompt_tokens":10,"completion_tokens":5}})).unwrap();
    assert_eq!(message.calls[0].arguments, "{\"command\":\"pwd\"}");
    assert_eq!(message.tokens, Some(15));
    assert!(message.reasoning_finished_at.is_some());
    apply_chat_payload(&mut message, &json!({"choices":[]})).unwrap();
    assert_eq!(message.tokens, Some(15));
}

fn tool_result(id: &str, image: bool) -> Message {
    let mut message = Message {
        role: "tool".into(),
        tool_call_id: id.into(),
        tool_name: "read".into(),
        text: format!("output of {id}"),
        ..Message::default()
    };
    if image {
        message.images.push(json!({
            "type": "image_url",
            "image_url": {"url": "data:image/png;base64,AAAA", "detail": "auto"}
        }));
    }
    message
}

fn assistant_calls(ids: &[&str]) -> Message {
    let mut message = Message::assistant();
    message.calls = ids
        .iter()
        .map(|id| ToolCall {
            id: (*id).into(),
            name: "read".into(),
            arguments: "{}".into(),
        })
        .collect();
    message
}

#[test]
fn tool_result_images_never_split_their_tool_group() {
    let models: super::super::config::Models =
        serde_json::from_str(include_str!("../../assets/models.example.json")).unwrap();
    let mut provider = models.providers["deepseek"].clone();
    let mut selection = Selection {
        provider: "deepseek".into(),
        model: provider.models[0].clone(),
        thinking: "off".into(),
    };
    provider.compat = Default::default();
    selection.model.compat = Default::default();
    selection.model.input = vec!["text".into(), "image".into()];
    let mut session = Session::new(std::path::Path::new("/project"), &selection, "rules".into());
    session
        .messages
        .push(Message::user("look at the screenshot".into()));
    session
        .messages
        .push(assistant_calls(&["call_a", "call_b"]));
    session.messages.push(tool_result("call_a", true));
    session.messages.push(tool_result("call_b", false));
    session.messages.push(assistant_calls(&["call_c"]));
    session.messages.push(tool_result("call_c", true));
    session
        .messages
        .push(assistant_calls(&["call_d", "call_e"]));
    session.messages.push(tool_result("call_d", false));
    session.messages.push(tool_result("call_e", true));
    let body = encoded_request(&session, &selection, &provider);
    let messages = body["messages"].as_array().unwrap();
    let roles: Vec<&str> = messages
        .iter()
        .map(|message| message["role"].as_str().unwrap())
        .collect();
    assert_eq!(
        roles,
        [
            "system",
            "user",
            "assistant",
            "tool",
            "tool",
            "user",
            "assistant",
            "tool",
            "user",
            "assistant",
            "tool",
            "tool",
            "user"
        ]
    );
    assert_eq!(messages[3]["tool_call_id"], "call_a");
    assert_eq!(messages[4]["tool_call_id"], "call_b");
    assert!(messages[5]["content"].is_array());
    assert_eq!(messages[6]["tool_calls"][0]["id"], "call_c");
    assert_eq!(messages[7]["tool_call_id"], "call_c");
    assert!(messages[8]["content"].is_array());
    assert_eq!(messages[9]["tool_calls"][0]["id"], "call_d");
    assert_eq!(messages[10]["tool_call_id"], "call_d");
    assert_eq!(messages[11]["tool_call_id"], "call_e");
    assert!(messages[12]["content"].is_array());
    // Providers reject any message between an assistant tool_calls turn and its results.
    for (index, message) in messages.iter().enumerate() {
        let calls = message["tool_calls"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if calls.is_empty() {
            continue;
        }
        let results = &messages[index + 1..index + 1 + calls.len()];
        assert!(results.iter().all(|result| result["role"] == "tool"));
        for call in calls {
            assert!(
                results
                    .iter()
                    .any(|result| result["tool_call_id"] == call["id"]),
                "missing result for {}",
                call["id"]
            );
        }
    }
}
