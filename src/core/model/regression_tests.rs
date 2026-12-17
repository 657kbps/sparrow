use super::*;
use crate::core::{config, session::Store, test_support::configured_home};
use axum::{Router, body::Body, http::HeaderMap, routing::post};
use serde_json::Value;
use std::{path::Path, time::Duration};

// Abort even when an assertion fails, rather than leaving a fixture listener alive.
struct Server(tokio::task::JoinHandle<()>);
impl Drop for Server {
    fn drop(&mut self) {
        self.0.abort();
    }
}
struct Fixture {
    selection: Selection,
    provider: Provider,
    _server: Server,
}
async fn fixture(home: &Path, app: Router) -> Fixture {
    let (_, models) = config::load(home).await.unwrap();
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
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    provider.base_url = format!("http://{}", listener.local_addr().unwrap());
    let server = Server(tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    }));
    Fixture {
        selection,
        provider,
        _server: server,
    }
}
fn timeouts(response_ms: u64, idle_ms: Option<u64>) -> Timeouts {
    Timeouts {
        response: Duration::from_millis(response_ms),
        idle: idle_ms.map(Duration::from_millis),
    }
}
fn answer(id: &str, text: &str) -> Value {
    json!({"type":"message","id":id,"role":"assistant","status":"completed",
        "content":[{"type":"output_text","text":text,"annotations":[]}]})
}
fn reasoning(id: &str, text: &str, encrypted: &str) -> Value {
    json!({"type":"reasoning","id":id,"summary":[{"type":"summary_text","text":text}],
        "encrypted_content":encrypted})
}
fn completed(output: Vec<Value>) -> Value {
    json!({"type":"response.completed","response":{"id":"resp","status":"completed","output":output,
        "usage":{"input_tokens":20,"output_tokens":5,"total_tokens":25}}})
}
fn sse(events: &[Value]) -> String {
    events
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect()
}

#[tokio::test]
async fn http_429_preserves_body_without_retry_even_with_a_compaction_recovery_code() {
    for code in [
        "rate_limit_exceeded",
        "compaction_not_supported",
        "context_length_exceeded",
    ] {
        let home = configured_home();
        let app = Router::new().route(
            "/responses",
            post(move || async move {
                (
                    axum::http::StatusCode::TOO_MANY_REQUESTS,
                    axum::Json(json!({"error":{"code":code,"message":"PRIVATE_PROVIDER_CONTENT"}})),
                )
            }),
        );
        let fixture = fixture(home.path(), app).await;
        let session = Session::new(home.path(), &fixture.selection, String::new());
        let error = stream_response(
            &reqwest::Client::new(),
            &fixture.provider,
            request(&session, &fixture.selection, &fixture.provider),
            timeouts(5_000, None),
            &CancellationToken::new(),
            |_| async { Ok(()) },
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("429"), "{code}: {error:#}");
        assert!(!error.is::<InputContextLimit>());
        assert!(!is_network_error(&error));
        assert!(is_provider_error(&error));
        assert!(!is_retryable_error(&error));
        assert!(error_for_user(&error).contains("PRIVATE_PROVIDER_CONTENT"));
    }
}

#[tokio::test]
async fn credential_switch_during_generation_cannot_relabel_or_replay_another_accounts_state() {
    let home = configured_home();
    let requests = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let captured = requests.clone();
    let app = Router::new().route(
        "/responses",
        post(
            move |headers: HeaderMap, axum::Json(body): axum::Json<Value>| {
                let requests = captured.clone();
                async move {
                    let mut requests = requests.lock().await;
                    let index = requests.len();
                    requests.push((headers["authorization"].to_str().unwrap().into(), body));
                    let encrypted = if index == 1 {
                        "encrypted-account-a"
                    } else {
                        "encrypted-account-b"
                    };
                    let event = completed(vec![
                        reasoning("reason", "thinking", encrypted),
                        answer("answer", "done"),
                    ]);
                    ([("content-type", "text/event-stream")], sse(&[event]))
                }
            },
        ),
    );
    let mut fixture = fixture(home.path(), app).await;
    let mut session = Session::new(home.path(), &fixture.selection, "instructions".into());
    for account in ["account-b", "account-a", "account-b"] {
        fixture.provider.api_key = Some(format!("access-{account}"));
        let expected_source = rig_backend::source(&fixture.provider, &fixture.selection.provider);
        session.messages.push(Message::user("continue".into()));
        let output = Arc::new(Mutex::new(Message::assistant()));
        stream_response(
            &reqwest::Client::new(),
            &fixture.provider,
            request(&session, &fixture.selection, &fixture.provider),
            timeouts(2000, Some(2000)),
            &CancellationToken::new(),
            |event| {
                let output = output.clone();
                async move { apply_event(&mut *output.lock().await, &event) }
            },
        )
        .await
        .unwrap();
        let mut output = output.lock().await.clone();
        assert_eq!(
            output.provider_state.as_ref().unwrap().source,
            expected_source
        );
        output.finished_at = Some(now());
        session.messages.push(output);
    }
    let requests = requests.lock().await;
    assert_eq!(requests[1].0, "Bearer access-account-a");
    assert!(!requests[1].1.to_string().contains("encrypted-account-b"));
    assert_eq!(requests[2].0, "Bearer access-account-b");
    assert!(!requests[2].1.to_string().contains("encrypted-account-a"));
    assert!(requests[2].1.to_string().contains("encrypted-account-b"));
}

#[tokio::test]
async fn final_restatements_and_part_order_replace_provisional_text_everywhere() {
    for reorder in [false, true] {
        let home = configured_home();
        let (events, expected_text, expected_reasoning) = if reorder {
            (
                vec![
                    json!({"type":"response.output_item.added","output_index":1,"item":answer("second", "")}),
                    json!({"type":"response.output_text.delta","output_index":1,"delta":"second"}),
                    completed(vec![answer("first", "first"), answer("second", "second")]),
                ],
                "firstsecond",
                "",
            )
        } else {
            let final_reasoning = reasoning("reason", "final reasoning", "private-state");
            let final_answer = answer("answer", "answer");
            (
                vec![
                    json!({"type":"response.output_item.added","output_index":0,"item":reasoning("reason", "", "")}),
                    json!({"type":"response.reasoning_summary_text.delta","output_index":0,"delta":"draft reasoning"}),
                    json!({"type":"response.output_item.done","output_index":0,"item":final_reasoning}),
                    json!({"type":"response.output_item.added","output_index":1,"item":answer("answer", "")}),
                    json!({"type":"response.output_text.delta","output_index":1,"delta":"draft"}),
                    json!({"type":"response.output_item.done","output_index":1,"item":final_answer}),
                    completed(vec![final_reasoning, final_answer]),
                ],
                "answer",
                "final reasoning",
            )
        };
        let wire = sse(&events);
        let app = Router::new().route(
            "/responses",
            post(move || {
                let wire = wire.clone();
                async move { ([("content-type", "text/event-stream")], wire) }
            }),
        );
        let fixture = fixture(home.path(), app).await;
        let mut session = Session::new(home.path(), &fixture.selection, "instructions".into());
        session.messages.push(Message::user("reply".into()));
        let output = Arc::new(Mutex::new(Message::assistant()));
        let provisional = Arc::new(Mutex::new(String::new()));
        let response = stream_response(
            &reqwest::Client::new(),
            &fixture.provider,
            request(&session, &fixture.selection, &fixture.provider),
            timeouts(2000, Some(2000)),
            &CancellationToken::new(),
            |event| {
                let output = output.clone();
                let provisional = provisional.clone();
                async move {
                    if let StreamEvent::Text(text) = &event {
                        provisional.lock().await.push_str(text);
                    }
                    apply_event(&mut *output.lock().await, &event)
                }
            },
        )
        .await
        .unwrap();
        assert_ne!(*provisional.lock().await, expected_text);
        let mut output = output.lock().await.clone();
        assert_eq!(output.text, expected_text);
        assert_eq!(output.reasoning, expected_reasoning);
        assert_eq!(output.text, response.text());
        assert_eq!(output.reasoning, response.reasoning());
        output.finished_at = Some(now());
        session.messages.push(output);
        let store = Store::new(home.path(), home.path());
        store.save(&session).await.unwrap();
        let restored = store.load(Some(&session.id)).await.unwrap().unwrap();
        assert_eq!(restored.messages[1].text, expected_text);
        assert_eq!(restored.messages[1].reasoning, expected_reasoning);
        assert!(
            !crate::core::compaction::serialize_conversation(
                &restored.messages.iter().cloned().collect::<Vec<_>>()
            )
            .contains("draft")
        );
        let auxiliary = complete_text_output(
            &reqwest::Client::new(),
            &fixture.provider,
            title_request("title", &fixture.selection, &fixture.provider),
            timeouts(2000, Some(2000)),
            &CancellationToken::new(),
            "Title",
        )
        .await
        .unwrap();
        assert_eq!(auxiliary, expected_text);
    }
}

#[tokio::test]
async fn lifecycle_frames_and_sse_comments_reset_raw_body_idle_timeouts() {
    for idle in [Some(250), None] {
        let home = configured_home();
        let app = Router::new().route(
            "/responses",
            post(|| async {
                let chunks = futures_util::stream::unfold(0, |index| async move {
                    if index > 10 {
                        return None;
                    }
                    if index > 0 {
                        tokio::time::sleep(Duration::from_millis(80)).await;
                    }
                    let chunk = if index == 10 {
                        sse(&[completed(vec![answer("answer", "done")])])
                    } else if index % 2 == 0 {
                        ": keepalive\n\n".into()
                    } else {
                        sse(&[json!({"type":"response.in_progress","response":{"id":"resp"}})])
                    };
                    Some((Ok::<_, std::io::Error>(chunk), index + 1))
                });
                (
                    [("content-type", "text/event-stream")],
                    Body::from_stream(chunks),
                )
            }),
        );
        let fixture = fixture(home.path(), app).await;
        let response = tokio::time::timeout(
            Duration::from_secs(5),
            stream_response(
                &reqwest::Client::new(),
                &fixture.provider,
                title_request("title", &fixture.selection, &fixture.provider),
                timeouts(200, idle),
                &CancellationToken::new(),
                |_| async { Ok(()) },
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(response.text(), "done");
    }
}

#[tokio::test]
async fn headers_and_stalled_raw_bodies_time_out_as_retryable_network_failures() {
    for stalled_body in [false, true] {
        let home = configured_home();
        let app = Router::new().route(
            "/responses",
            post(move || async move {
                if !stalled_body {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
                let body = Body::from_stream(futures_util::stream::pending::<
                    Result<bytes::Bytes, std::io::Error>,
                >());
                ([("content-type", "text/event-stream")], body)
            }),
        );
        let fixture = fixture(home.path(), app).await;
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            stream_response(
                &reqwest::Client::new(),
                &fixture.provider,
                title_request("title", &fixture.selection, &fixture.provider),
                timeouts(100, Some(100)),
                &CancellationToken::new(),
                |_| async { Ok(()) },
            ),
        )
        .await
        .unwrap();
        let error = result.unwrap_err();
        assert!(is_network_error(&error));
        assert!(error.to_string().contains(if stalled_body {
            "Model stream idle timeout"
        } else {
            "Model response headers timed out"
        }));
    }
}

#[tokio::test]
async fn disabled_idle_timeout_still_allows_cancelling_a_stalled_stream() {
    let home = configured_home();
    let app = Router::new().route(
        "/responses",
        post(|| async {
            let body = Body::from_stream(futures_util::stream::pending::<
                Result<bytes::Bytes, std::io::Error>,
            >());
            ([("content-type", "text/event-stream")], body)
        }),
    );
    let fixture = fixture(home.path(), app).await;
    let client = reqwest::Client::new();
    let cancel = CancellationToken::new();
    let operation = stream_response(
        &client,
        &fixture.provider,
        title_request("title", &fixture.selection, &fixture.provider),
        timeouts(1000, None),
        &cancel,
        |_| async { Ok(()) },
    );
    let cancel_operation = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        cancel.cancel();
    };
    let (result, _) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(2), operation),
        cancel_operation
    );
    assert_eq!(
        result.unwrap().unwrap_err().to_string(),
        "Generation cancelled"
    );
}

#[tokio::test]
async fn responses_requests_carry_no_session_header() {
    let home = configured_home();
    let headers = Arc::new(Mutex::new(Vec::<HeaderMap>::new()));
    let captured = headers.clone();
    let app = Router::new().route(
        "/responses",
        post(move |headers: HeaderMap| {
            let captured = captured.clone();
            async move {
                captured.lock().await.push(headers);
                let event = completed(vec![answer("answer", "done")]);
                ([("content-type", "text/event-stream")], sse(&[event]))
            }
        }),
    );
    let fixture = fixture(home.path(), app).await;
    assert_eq!(fixture.provider.api, "openai-responses");
    let mut session = Session::new(home.path(), &fixture.selection, "instructions".into());
    session.messages.push(Message::user("hello".into()));
    let output = Arc::new(Mutex::new(Message::assistant()));
    stream_response(
        &reqwest::Client::new(),
        &fixture.provider,
        request(&session, &fixture.selection, &fixture.provider),
        timeouts(2000, Some(2000)),
        &CancellationToken::new(),
        |event| {
            let output = output.clone();
            async move { apply_event(&mut *output.lock().await, &event) }
        },
    )
    .await
    .unwrap();
    let headers = headers.lock().await;
    assert_eq!(headers.len(), 1);
    for name in ["session_id", "session-id", "x-client-request-id"] {
        assert!(!headers[0].contains_key(name));
    }
}

fn anthropic_sse(events: &[Value]) -> String {
    events
        .iter()
        .map(|event| {
            format!(
                "event: {}\ndata: {event}\n\n",
                event["type"].as_str().unwrap()
            )
        })
        .collect()
}

#[tokio::test]
async fn anthropic_replay_preserves_thinking_signatures_prompt_caching_and_usage() {
    use axum::Json;
    let home = configured_home();
    let headers_seen = Arc::new(Mutex::new(Vec::<HeaderMap>::new()));
    let bodies_seen = Arc::new(Mutex::new(Vec::<Value>::new()));
    let h = headers_seen.clone();
    let b = bodies_seen.clone();

    let app = Router::new().route(
        "/v1/messages",
        post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let h = h.clone();
            let b = b.clone();
            async move {
                let turn = {
                    let mut list = b.lock().await;
                    list.push(body);
                    list.len()
                };
                h.lock().await.push(headers);
                let events = if turn == 1 {
                    vec![
                        json!({"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"claude-sonnet-4-6","content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":100,"cache_read_input_tokens":800,"cache_creation_input_tokens":100,"output_tokens":0}}}),
                        json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}),
                        json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Plan carefully."}}),
                        json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig-exact-123"}}),
                        json!({"type":"content_block_stop","index":0}),
                        json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"read","input":{}}}),
                        json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"a.txt\"}"}}),
                        json!({"type":"content_block_stop","index":1}),
                        json!({"type":"message_delta","delta":{"stop_reason":"tool_use","stop_sequence":null},"usage":{"output_tokens":40}}),
                        json!({"type":"message_stop"}),
                    ]
                } else {
                    vec![
                        json!({"type":"message_start","message":{"id":"msg_2","type":"message","role":"assistant","model":"claude-sonnet-4-6","content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":50,"cache_read_input_tokens":950,"cache_creation_input_tokens":0,"output_tokens":0}}}),
                        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"All done"}}),
                        json!({"type":"content_block_stop","index":0}),
                        json!({"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":12}}),
                        json!({"type":"message_stop"}),
                    ]
                };
                ([("content-type", "text/event-stream")], anthropic_sse(&events))
            }
        }),
    );

    let mut fixture = fixture(home.path(), app).await;
    fixture.provider.rig_provider = Some("anthropic".into());
    fixture.provider.api = "anthropic-messages".into();
    fixture.provider.api_key = Some("sk-ant-test".into());
    fixture.selection.provider = "anthropic".into();
    fixture.selection.model.id = "claude-sonnet-4-6".into();
    fixture.selection.model.reasoning = true;
    fixture.selection.thinking = "medium".into();

    let mut session = Session::new(home.path(), &fixture.selection, "You are helpful.".into());
    session.messages.push(Message::user("read a.txt".into()));

    let assistant_msg = Arc::new(Mutex::new(Message::assistant()));
    stream_response(
        &reqwest::Client::new(),
        &fixture.provider,
        request(&session, &fixture.selection, &fixture.provider),
        timeouts(2000, Some(2000)),
        &CancellationToken::new(),
        |event| {
            let assistant_msg = assistant_msg.clone();
            async move { apply_event(&mut *assistant_msg.lock().await, &event) }
        },
    )
    .await
    .unwrap();
    let mut assistant_msg = assistant_msg.lock().await.clone();
    assistant_msg.finished_at = Some(now());

    let usage = assistant_msg.usage.as_ref().unwrap();
    assert_eq!(usage.input_tokens, Some(1000));
    assert_eq!(usage.cached_input_tokens, Some(800));
    assert_eq!(usage.cache_hit_rate(), Some(80.0));
    assert_eq!(
        assistant_msg.provider_state.as_ref().unwrap().protocol,
        "anthropic-messages"
    );

    session.messages.push(assistant_msg);
    session.messages.push(Message {
        role: "tool".into(),
        text: "hello".into(),
        tool_call_id: "toolu_1".into(),
        tool_name: "read".into(),
        finished_at: Some(now()),
        ..Message::default()
    });

    let store = Store::new(home.path(), home.path());
    store.save(&session).await.unwrap();
    let restored = store.load(Some(&session.id)).await.unwrap().unwrap();

    let turn2 = Arc::new(Mutex::new(Message::assistant()));
    stream_response(
        &reqwest::Client::new(),
        &fixture.provider,
        request(&restored, &fixture.selection, &fixture.provider),
        timeouts(2000, Some(2000)),
        &CancellationToken::new(),
        |event| {
            let turn2 = turn2.clone();
            async move { apply_event(&mut *turn2.lock().await, &event) }
        },
    )
    .await
    .unwrap();
    assert_eq!(turn2.lock().await.text, "All done");

    let headers = headers_seen.lock().await;
    assert_eq!(headers[0].get("x-api-key").unwrap(), "sk-ant-test");
    assert_eq!(headers[0].get("anthropic-version").unwrap(), "2023-06-01");
    for name in ["session_id", "session-id", "x-client-request-id"] {
        assert!(!headers[0].contains_key(name));
    }

    let bodies = bodies_seen.lock().await;
    assert_eq!(bodies.len(), 2);
    // Prompt caching marks final tool, system block, and trailing non-assistant message.
    let tools = bodies[0]["tools"].as_array().unwrap();
    assert_eq!(tools.last().unwrap()["cache_control"]["type"], "ephemeral");
    let sys = bodies[0]["system"].as_array().unwrap();
    assert_eq!(sys.last().unwrap()["cache_control"]["type"], "ephemeral");
    assert_eq!(bodies[1]["system"], bodies[0]["system"]);

    let replay_assistant = &bodies[1]["messages"][1];
    assert_eq!(replay_assistant["role"], "assistant");
    assert_eq!(replay_assistant["content"][0]["type"], "thinking");
    assert_eq!(
        replay_assistant["content"][0]["thinking"],
        "Plan carefully."
    );
    assert_eq!(replay_assistant["content"][0]["signature"], "sig-exact-123");
    assert_eq!(replay_assistant["content"][1]["type"], "tool_use");
    assert_eq!(replay_assistant["content"][1]["id"], "toolu_1");

    let replay_tool_result = &bodies[1]["messages"][2];
    assert_eq!(replay_tool_result["role"], "user");
    assert_eq!(replay_tool_result["content"][0]["type"], "tool_result");
    assert_eq!(replay_tool_result["content"][0]["tool_use_id"], "toolu_1");
    assert_eq!(
        replay_tool_result["content"][0]["cache_control"]["type"],
        "ephemeral"
    );
}

#[tokio::test]
async fn anthropic_max_tokens_and_529_vs_429_retry_policies_are_enforced() {
    let home = configured_home();
    let mode = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let route_mode = mode.clone();
    let app = Router::new().route(
        "/v1/messages",
        post(move || {
            let route_mode = route_mode.clone();
            async move {
                use axum::{http::StatusCode, response::IntoResponse};
                match route_mode.load(std::sync::atomic::Ordering::Relaxed) {
                    0 => {
                        let events = vec![
                            json!({"type":"message_start","message":{"id":"msg_cut","type":"message","role":"assistant","model":"claude-sonnet-4-6","content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":10,"output_tokens":0}}}),
                            json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_cut","name":"read","input":{}}}),
                            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"a.txt\"}"}}),
                            json!({"type":"content_block_stop","index":0}),
                            json!({"type":"message_delta","delta":{"stop_reason":"max_tokens","stop_sequence":null},"usage":{"output_tokens":50}}),
                            json!({"type":"message_stop"}),
                        ];
                        ([("content-type", "text/event-stream")], anthropic_sse(&events))
                            .into_response()
                    }
                    1 => (
                        StatusCode::from_u16(529).unwrap(),
                        r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
                    )
                        .into_response(),
                    _ => (
                        StatusCode::TOO_MANY_REQUESTS,
                        r#"{"type":"error","error":{"type":"rate_limit_error","message":"Rate limited"}}"#,
                    )
                        .into_response(),
                }
            }
        }),
    );
    let mut fixture = fixture(home.path(), app).await;
    fixture.provider.rig_provider = Some("anthropic".into());
    fixture.provider.api = "anthropic-messages".into();
    fixture.provider.api_key = Some("sk-ant-test".into());
    fixture.selection.provider = "anthropic".into();
    fixture.selection.model.id = "claude-sonnet-4-6".into();

    let mut session = Session::new(home.path(), &fixture.selection, String::new());
    session.messages.push(Message::user("hi".into()));
    let err = stream_response(
        &reqwest::Client::new(),
        &fixture.provider,
        request(&session, &fixture.selection, &fixture.provider),
        timeouts(2000, Some(2000)),
        &CancellationToken::new(),
        |_| async { Ok(()) },
    )
    .await
    .unwrap_err();
    assert!(err.is::<OutputTokenLimit>());

    mode.store(1, std::sync::atomic::Ordering::Relaxed);
    let overloaded = stream_response(
        &reqwest::Client::new(),
        &fixture.provider,
        request(&session, &fixture.selection, &fixture.provider),
        timeouts(2000, Some(2000)),
        &CancellationToken::new(),
        |_| async { Ok(()) },
    )
    .await
    .unwrap_err();
    assert!(is_provider_error(&overloaded));
    assert!(is_retryable_error(&overloaded));

    mode.store(2, std::sync::atomic::Ordering::Relaxed);
    let rate_limit = stream_response(
        &reqwest::Client::new(),
        &fixture.provider,
        request(&session, &fixture.selection, &fixture.provider),
        timeouts(2000, Some(2000)),
        &CancellationToken::new(),
        |_| async { Ok(()) },
    )
    .await
    .unwrap_err();
    assert!(is_provider_error(&rate_limit));
    assert!(is_rate_limit_error(&rate_limit));
    assert!(!is_retryable_error(&rate_limit));
}
