use super::*;
use crate::protocol::{ConversationItem, ItemKind};
use std::{sync::atomic::Ordering, time::Duration};

fn retries(state: &crate::protocol::AgentState) -> Vec<&ConversationItem> {
    state
        .items
        .iter()
        .filter(|item| {
            item.kind == ItemKind::Notice
                && matches!(item.status.as_deref(), Some("retrying" | "retryError"))
        })
        .collect()
}

async fn wait_retry(service: &Service, attempt: usize) -> crate::protocol::AgentState {
    let mut changes = service.subscribe();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state = state(service).await;
            if retries(&state).len() == attempt
                && retries(&state).last().unwrap().status.as_deref() == Some("retrying")
            {
                return state;
            }
            changes.changed().await.unwrap();
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn stream_retries_show_progress_then_remove_notices_and_failed_fragments() {
    let (home, service, mock, server) = fixture("retry-success", json!({"*":"allow"})).await;
    service
        .call("agent.prompt", json!({"text":"hello"}))
        .await
        .unwrap();
    for attempt in 1..=2 {
        let state = wait_retry(&service, attempt).await;
        assert!(state.busy);
        assert!(state.error.is_none());
        let notices = retries(&state);
        assert_eq!(
            notices.last().unwrap().text,
            format!("Network error, retrying automatically ({attempt}/3)...")
        );
        assert!(notices.last().unwrap().started_at.is_some());
        assert!(notices.last().unwrap().finished_at.is_none());
        for notice in &notices[..attempt - 1] {
            assert_eq!(notice.status.as_deref(), Some("retryError"));
            assert!(notice.finished_at.is_some());
        }
        let saved = super::super::session::Store::new(home.path(), home.path())
            .load(None)
            .await
            .unwrap()
            .unwrap();
        assert!(
            !serde_json::to_string(&saved)
                .unwrap()
                .contains("retrying automatically")
        );
    }
    wait_idle(&service).await;
    let snapshot = state(&service).await;
    assert!(snapshot.error.is_none(), "{:?}", snapshot.error);
    assert!(retries(&snapshot).is_empty());
    assert_eq!(snapshot.context_tokens, Some(40));
    assert_eq!(
        snapshot
            .items
            .iter()
            .filter(|item| item.kind == ItemKind::Assistant)
            .map(|item| item.text.as_str())
            .collect::<Vec<_>>(),
        ["done"]
    );
    assert!(!home.path().join("should-not-run.txt").exists());
    let requests = mock.requests.lock().await;
    assert_eq!(requests.len(), 3);
    assert!(requests.windows(2).all(|pair| pair[0] == pair[1]));
    drop(requests);
    let saved = super::super::session::Store::new(home.path(), home.path())
        .load(None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.messages.len(), 2);
    let text = serde_json::to_string(&saved).unwrap();
    for discarded in [
        "retrying automatically",
        "discarded reasoning",
        "partial answer",
        "discarded-call",
    ] {
        assert!(!text.contains(discarded), "{discarded}");
    }
    assert_eq!(
        saved.messages[1].usage.as_ref().unwrap().total_tokens,
        Some(40)
    );
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn the_third_retry_can_succeed_for_timeouts_and_unfinished_sse() {
    for mode in [
        "retry-third-success",
        "retry-timeout-success",
        "retry-eof-success",
    ] {
        let (home, service, mock, server) = fixture(mode, json!({"*":"allow"})).await;
        if mode == "retry-timeout-success" {
            let path = home.path().join(".config/sparrow/config.json");
            let mut config: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            config["agent"] = json!({"requestTimeoutMs":100});
            std::fs::write(path, serde_json::to_vec(&config).unwrap()).unwrap();
            service.call("agent.reload", json!({})).await.unwrap();
        }
        service
            .call("agent.prompt", json!({"text":"hello"}))
            .await
            .unwrap();
        wait_idle(&service).await;
        let state = state(&service).await;
        assert!(state.error.is_none(), "{mode}: {:?}", state.error);
        assert!(retries(&state).is_empty(), "{mode}");
        assert_eq!(
            mock.count.load(Ordering::Relaxed),
            if mode == "retry-third-success" { 4 } else { 3 },
            "{mode}"
        );
        assert!(state.items.iter().any(|item| item.text == "done"), "{mode}");
        assert!(
            !state
                .items
                .iter()
                .any(|item| item.text.contains("discarded")),
            "{mode}"
        );
        service.close().await.unwrap();
        server.abort();
        let _ = server.await;
    }
}

#[tokio::test]
async fn missing_terminal_events_retry_original_requests_for_every_protocol() {
    use axum::{Router, body::Bytes, http::HeaderMap, routing::post};
    use std::sync::Arc;
    for api in [
        "openai-completions",
        "openai-responses",
        "anthropic-messages",
    ] {
        for done_marker in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let requests = Arc::new(tokio::sync::Mutex::new(Vec::<Value>::new()));
            let captured = requests.clone();
            let path = match api {
                "openai-completions" => "/chat/completions",
                "anthropic-messages" => "/v1/messages",
                _ => "/responses",
            };
            let app = Router::new().route(path, post(move |headers: HeaderMap, bytes: Bytes| {
                let captured = captured.clone();
                async move {
                    assert!(headers.get("content-encoding").is_none());
                    let bytes = bytes.to_vec();
                    let body: Value = serde_json::from_slice(&bytes).unwrap();
                    let title = body.to_string().contains("automated session title generator");
                    let first = if title { false } else {
                        let mut requests = captured.lock().await;
                        requests.push(body);
                        requests.len() == 1
                    };
                    let text = if title { "A title" } else { "done" };
                    let events = match (api, first) {
                        ("openai-completions", true) => vec![json!({"choices":[{"delta":{"content":"discarded text","reasoning_content":"discarded reasoning",
                            "tool_calls":[{"index":0,"id":"discarded_call","function":{"name":"bash","arguments":"{\"command\":\"touch should-not-run.txt\"}"}}]}}],
                            "usage":{"prompt_tokens":100,"completion_tokens":40,"prompt_tokens_details":{"cached_tokens":80}}})],
                        ("openai-completions", false) => vec![json!({"choices":[{"delta":{"content":text},"finish_reason":"stop"}],
                            "usage":{"prompt_tokens":20,"completion_tokens":5,"total_tokens":25,"prompt_tokens_details":{"cached_tokens":12}}})],
                        ("anthropic-messages", true) => vec![
                            json!({"type":"message_start","message":{"id":"msg_discarded","type":"message","role":"assistant","model":"model","content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":100,"output_tokens":0}}}),
                            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"discarded text"}}),
                            json!({"type":"content_block_stop","index":0}),
                            json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"discarded_call","name":"bash","input":{}}}),
                            json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"command\":\"touch should-not-run.txt\"}"}}),
                            json!({"type":"content_block_stop","index":1}),
                        ],
                        ("anthropic-messages", false) => vec![
                            json!({"type":"message_start","message":{"id":"msg_success","type":"message","role":"assistant","model":"model","content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":8,"cache_read_input_tokens":12,"cache_creation_input_tokens":0,"output_tokens":0}}}),
                            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}),
                            json!({"type":"content_block_stop","index":0}),
                            json!({"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":5}}),
                            json!({"type":"message_stop"}),
                        ],
                        (_, true) => vec![
                            json!({"type":"response.output_item.added","output_index":0,"item":{"type":"message","id":"discarded_message","role":"assistant","content":[]}}),
                            json!({"type":"response.output_text.delta","output_index":0,"delta":"discarded text"}),
                            json!({"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","id":"fc_discarded","call_id":"discarded_call","name":"bash","arguments":"{\"command\":\"touch should-not-run.txt\"}"}}),
                        ],
                        (_, false) => vec![json!({"type":"response.completed","response":{"id":"resp_success","status":"completed",
                            "output":[{"type":"message","id":"msg_success","role":"assistant","status":"completed","content":[{"type":"output_text","text":text}]}],
                            "usage":{"input_tokens":20,"output_tokens":5,"total_tokens":25,"input_tokens_details":{"cached_tokens":12}}}})],
                    };
                    let mut stream = if api == "anthropic-messages" {
                        events
                            .iter()
                            .map(|event| format!("event: {}\ndata: {event}\n\n", event["type"].as_str().unwrap()))
                            .collect::<String>()
                    } else {
                        events
                            .iter()
                            .map(|event| format!("data: {event}\n\n"))
                            .collect::<String>()
                    };
                    if done_marker && api != "anthropic-messages" {
                        stream.push_str("data: [DONE]\n\n");
                    }
                    ([("content-type", "text/event-stream")], stream)
                }
            }));
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let directory = home.path().join(".config/sparrow");
            tokio::fs::create_dir_all(&directory).await.unwrap();
            tokio::fs::write(
                directory.join("config.json"),
                serde_json::to_vec(&json!({
                    "defaultModel":"test/model/off"
                }))
                .unwrap(),
            )
            .await
            .unwrap();
            tokio::fs::write(directory.join("models.json"), serde_json::to_vec(&json!({"providers":{"test":{
                "api":api,"baseUrl":url,"models":[{"id":"model","name":"Mock","reasoning":false,"contextWindow":100000,"maxTokens":4096}]
            }}})).unwrap()).await.unwrap();
            let service = Service::new(home.path().into(), home.path().into()).unwrap();
            initialize(&service).await;
            service
                .call("agent.prompt", json!({"text":"hello"}))
                .await
                .unwrap();
            wait_idle(&service).await;
            let snapshot = state(&service).await;
            assert!(
                snapshot.error.is_none(),
                "{api}, done={done_marker}: {:?}",
                snapshot.error
            );
            assert!(retries(&snapshot).is_empty());
            assert_eq!(
                snapshot
                    .items
                    .iter()
                    .filter(|item| item.kind == ItemKind::Assistant)
                    .map(|item| item.text.as_str())
                    .collect::<Vec<_>>(),
                ["done"]
            );
            assert!(!home.path().join("should-not-run.txt").exists());
            let requests = requests.lock().await;
            assert_eq!(requests.len(), 2, "{api}, done={done_marker}");
            assert_eq!(
                requests[0], requests[1],
                "retry must not include failed output"
            );
            drop(requests);
            let saved = super::super::session::Store::new(home.path(), home.path())
                .load(None)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(saved.messages.len(), 2);
            assert!(
                !serde_json::to_string(&saved.messages)
                    .unwrap()
                    .contains("discarded")
            );
            assert_eq!(
                saved.messages[1].usage.as_ref().unwrap().total_tokens,
                Some(25)
            );
            service.close().await.unwrap();
            server.abort();
            let _ = server.await;
        }
    }
}

#[tokio::test]
async fn exhausted_retries_keep_three_failed_notices_but_not_on_session_resume() {
    let (home, service, mock, server) = fixture("truncated-stream", json!({"*":"allow"})).await;
    service
        .call("agent.prompt", json!({"text":"hello"}))
        .await
        .unwrap();
    wait_idle(&service).await;
    let snapshot = state(&service).await;
    assert_eq!(mock.count.load(Ordering::Relaxed), 4);
    assert!(
        snapshot
            .error
            .as_deref()
            .unwrap()
            .contains("failed after 3 automatic retries")
    );
    let notices = retries(&snapshot);
    assert_eq!(notices.len(), 3);
    for (index, notice) in notices.iter().enumerate() {
        assert_eq!(notice.status.as_deref(), Some("retryError"));
        assert!(notice.text.contains(&format!("({}/3)", index + 1)));
        assert!(notice.finished_at.is_some());
    }
    assert!(!home.path().join("should-not-run.txt").exists());
    let path = super::super::session::Store::new(home.path(), home.path());
    let saved = path.load(None).await.unwrap().unwrap();
    assert!(
        !serde_json::to_string(&saved)
            .unwrap()
            .contains("retrying automatically")
    );
    // Reopening even the same session clears runtime-only notices.
    service
        .call("session.resume", json!({"id":snapshot.session_id}))
        .await
        .unwrap();
    assert!(retries(&state(&service).await).is_empty());
    service.close().await.unwrap();
    let restored = Service::new(home.path().into(), home.path().into()).unwrap();
    restored
        .call("agent.initialize", json!({"resume":true}))
        .await
        .unwrap();
    assert!(retries(&state(&restored).await).is_empty());
    restored.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn cancellation_during_backoff_or_a_retry_stops_immediately() {
    for in_flight in [false, true] {
        let (_home, service, mock, server) = fixture("retry-open", json!({"*":"allow"})).await;
        service
            .call("agent.prompt", json!({"text":"hello"}))
            .await
            .unwrap();
        wait_retry(&service, 1).await;
        if in_flight {
            tokio::time::timeout(Duration::from_secs(2), async {
                while mock.count.load(Ordering::Relaxed) < 2 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
        }
        tokio::time::timeout(
            Duration::from_secs(3),
            service.call("agent.cancel", json!({})),
        )
        .await
        .unwrap()
        .unwrap();
        let state = state(&service).await;
        assert!(!state.busy);
        assert!(state.error.is_none());
        assert_eq!(
            mock.count.load(Ordering::Relaxed),
            if in_flight { 2 } else { 1 }
        );
        assert_eq!(retries(&state).len(), 1);
        assert_eq!(retries(&state)[0].status.as_deref(), Some("retryError"));
        service.close().await.unwrap();
        server.abort();
        let _ = server.await;
    }
}

#[tokio::test]
async fn http_errors_and_malformed_responses_keep_their_existing_retry_policy() {
    for mode in ["retry-http-error", "invalid-stream-json", "retry-invalid"] {
        let (_home, service, mock, server) = fixture(mode, json!({"*":"allow"})).await;
        service
            .call("agent.prompt", json!({"text":"hello"}))
            .await
            .unwrap();
        wait_idle(&service).await;
        let state = state(&service).await;
        let after_network = mode == "retry-invalid";
        assert!(state.error.is_some());
        assert_eq!(
            mock.count.load(Ordering::Relaxed),
            if after_network { 2 } else { 1 }
        );
        assert_eq!(retries(&state).len(), usize::from(after_network));
        if mode == "retry-http-error" {
            assert!(
                state
                    .error
                    .as_deref()
                    .unwrap()
                    .ends_with("private-server-error")
            );
        } else {
            assert!(!state.error.as_deref().unwrap().contains("private-"));
        }
        service.close().await.unwrap();
        server.abort();
        let _ = server.await;
    }
}

#[tokio::test]
async fn provider_errors_retry_identical_requests_without_feeding_diagnostics_to_the_model() {
    for mode in ["retry-http-error-success", "retry-provider-error-success"] {
        let (home, service, mock, server) = fixture(mode, json!({"*":"allow"})).await;
        service
            .call("agent.prompt", json!({"text":"hello"}))
            .await
            .unwrap();
        let snapshot = wait_retry(&service, 1).await;
        let notices = retries(&snapshot);
        assert!(
            notices[0]
                .text
                .starts_with("Provider error, retrying automatically")
        );
        let detail = notices[0].output.as_deref().unwrap();
        assert!(
            detail.contains("private-upstream-error apiKey=test-key prompt=原始请求"),
            "{detail}"
        );
        if mode == "retry-http-error-success" {
            // Existing HTTP 503 retry behavior is preserved.
            assert!(detail.contains("status=Some(503)"));
            assert!(detail.ends_with("  {\"error\": {\"code\": \"server_error\", \"message\": \"private-upstream-error apiKey=test-key prompt=原始请求\"}}\n"));
        } else {
            // This is the newly retryable case, not a new HTTP-status policy.
            assert!(detail.contains("status=None"));
        }
        wait_idle(&service).await;
        let snapshot = state(&service).await;
        assert!(snapshot.error.is_none(), "{:?}", snapshot.error);
        assert!(retries(&snapshot).is_empty());
        assert_eq!(mock.count.load(Ordering::Relaxed), 3);
        {
            let requests = mock.requests.lock().await;
            assert!(requests.windows(2).all(|pair| pair[0] == pair[1]));
            assert!(
                !requests
                    .iter()
                    .any(|request| request.to_string().contains("private-upstream-error"))
            );
        }
        let saved = super::super::session::Store::new(home.path(), home.path())
            .load(None)
            .await
            .unwrap()
            .unwrap();
        assert!(
            !serde_json::to_string(&saved)
                .unwrap()
                .contains("private-upstream-error")
        );
        service.close().await.unwrap();
        server.abort();
        let _ = server.await;
    }
}

#[tokio::test]
async fn exhausted_provider_errors_remain_verbatim_only_in_user_state_not_later_requests() {
    for mode in [
        "retry-provider-error-exhausted",
        "retry-provider-error-invalid-key",
    ] {
        let (home, service, mock, server) = fixture(mode, json!({"*":"allow"})).await;
        service
            .call("agent.prompt", json!({"text":"hello"}))
            .await
            .unwrap();
        wait_idle(&service).await;
        let snapshot = state(&service).await;
        assert_eq!(mock.count.load(Ordering::Relaxed), 4);
        let marker = "private-upstream-error apiKey=test-key prompt=原始请求";
        let error = snapshot.error.as_deref().unwrap();
        assert!(
            error.contains("failed after 3 automatic retries"),
            "{error}"
        );
        assert!(error.contains(marker), "{error}");
        assert!(error.contains("status=None"), "{error}");
        let notices = retries(&snapshot);
        assert_eq!(notices.len(), 3);
        assert!(
            notices
                .iter()
                .all(|notice| notice.status.as_deref() == Some("retryError")
                    && notice.output.as_deref().unwrap().contains(marker))
        );
        let store = super::super::session::Store::new(home.path(), home.path());
        let saved = store.load(None).await.unwrap().unwrap();
        assert!(!serde_json::to_string(&saved).unwrap().contains(marker));
        prompt_and_wait(&service, "continue").await;
        assert!(state(&service).await.error.is_none());
        service.call("agent.compact", json!({})).await.unwrap();
        wait_idle(&service).await;
        assert!(state(&service).await.error.is_none());
        assert!(
            !mock
                .requests
                .lock()
                .await
                .iter()
                .any(|request| request.to_string().contains(marker))
        );
        assert!(
            !serde_json::to_string(&store.load(None).await.unwrap().unwrap())
                .unwrap()
                .contains(marker)
        );
        service.close().await.unwrap();
        server.abort();
        let _ = server.await;
    }
}

#[tokio::test]
async fn rate_limits_are_shown_verbatim_without_retry_and_never_replayed_to_the_model() {
    let (home, service, mock, server) = fixture("rate-limit-once", json!({"*":"allow"})).await;
    service
        .call("agent.prompt", json!({"text":"hello"}))
        .await
        .unwrap();
    wait_idle(&service).await;
    let snapshot = state(&service).await;
    let error = snapshot.error.as_deref().unwrap();
    assert!(error.contains("status=Some(429)"), "{error}");
    assert!(error.ends_with("  {\"error\": {\"code\": \"context_length_exceeded\", \"message\": \"private-upstream-error apiKey=test-key prompt=原始请求\"}}\n"));
    assert_eq!(mock.count.load(Ordering::Relaxed), 1);
    assert!(retries(&snapshot).is_empty());
    let store = super::super::session::Store::new(home.path(), home.path());
    assert!(
        !serde_json::to_string(&store.load(None).await.unwrap().unwrap())
            .unwrap()
            .contains("private-upstream-error")
    );
    prompt_and_wait(&service, "continue").await;
    service.call("agent.compact", json!({})).await.unwrap();
    wait_idle(&service).await;
    assert!(state(&service).await.error.is_none());
    assert!(
        !mock
            .requests
            .lock()
            .await
            .iter()
            .any(|request| request.to_string().contains("private-upstream-error"))
    );
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn cancelling_a_provider_error_retry_does_not_start_another_request() {
    let (_home, service, mock, server) =
        fixture("retry-provider-error-exhausted", json!({"*":"allow"})).await;
    service
        .call("agent.prompt", json!({"text":"hello"}))
        .await
        .unwrap();
    wait_retry(&service, 1).await;
    service.call("agent.cancel", json!({})).await.unwrap();
    assert!(state(&service).await.error.is_none());
    assert_eq!(mock.count.load(Ordering::Relaxed), 1);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn connection_failures_get_exactly_three_retries() {
    let (home, service, mock, server) = fixture("retry-success", json!({"*":"allow"})).await;
    // Bind and immediately drop a listener to obtain a genuinely closed loopback
    // port; a bound-without-listen socket drops SYN packets on macOS until timeout.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let path = home.path().join(".config/sparrow/models.json");
    let mut models: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    models["providers"]["test"]["baseUrl"] = json!(format!("http://{address}/private-endpoint"));
    std::fs::write(path, serde_json::to_vec(&models).unwrap()).unwrap();
    service.call("agent.reload", json!({})).await.unwrap();
    service
        .call("agent.prompt", json!({"text":"hello"}))
        .await
        .unwrap();
    wait_idle(&service).await;
    let state = state(&service).await;
    assert_eq!(retries(&state).len(), 3);
    let error = state.error.as_deref().unwrap();
    assert!(
        error.contains("Model request failed after 3 automatic retries"),
        "{error}"
    );
    assert!(error.contains("(http,"), "{error}");
    assert!(!error.contains("private-endpoint"), "{error}");
    assert_eq!(mock.count.load(Ordering::Relaxed), 0);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn retry_notices_are_cleared_while_attempt_is_streaming_reasoning() {
    let (_home, service, _mock, server) =
        fixture("retry-reasoning-stream", json!({"*":"allow"})).await;
    service
        .call("agent.prompt", json!({"text":"hello"}))
        .await
        .unwrap();

    // Poll until the streaming reasoning chunk is applied
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let state = state(&service).await;
            if let Some(msg) = state
                .items
                .iter()
                .find(|i| i.kind == ItemKind::Thinking)
                && msg.text.contains("thinking about it")
            {
                // When assistant is streaming reasoning during retry attempt, retry notices must be cleared!
                assert!(
                    retries(&state).is_empty(),
                    "Expected retry notices to be cleared while streaming reasoning, but found: {:?}",
                    retries(&state)
                );
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    wait_idle(&service).await;
    let state = state(&service).await;
    assert!(retries(&state).is_empty());
    assert!(state.error.is_none());
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn compaction_retries_use_fresh_summary_buffers_and_ephemeral_notices() {
    let (home, service, mock, server) =
        fixture("summary-retry-success", json!({"*":"allow"})).await;
    allow_short_compaction(&service, home.path()).await;
    prompt_and_wait(&service, "first").await;
    service.call("agent.compact", json!({})).await.unwrap();
    wait_retry(&service, 1).await;
    wait_idle(&service).await;
    let state = state(&service).await;
    assert!(state.error.is_none(), "{:?}", state.error);
    assert!(retries(&state).is_empty());
    assert_eq!(mock.count.load(Ordering::Relaxed), 4);
    let requests = mock.requests.lock().await;
    assert!(requests[1..].windows(2).all(|pair| pair[0] == pair[1]));
    drop(requests);
    let saved = super::super::session::Store::new(home.path(), home.path())
        .load(None)
        .await
        .unwrap()
        .unwrap();
    assert!(saved.summary.is_empty());
    assert!(
        saved
            .active_checkpoint()
            .unwrap()
            .replacement
            .last()
            .unwrap()
            .text
            .contains("summary")
    );
    assert_eq!(saved.messages.len(), 2);
    assert_eq!(saved.first_kept, 2);
    assert!(
        !serde_json::to_string(&saved)
            .unwrap()
            .contains("retrying automatically")
    );
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn retrying_a_later_model_request_never_reexecutes_completed_tools() {
    let (home, service, mock, server) = fixture("tool-retry-success", json!({"*":"allow"})).await;
    service
        .call("agent.prompt", json!({"text":"create file"}))
        .await
        .unwrap();
    wait_idle(&service).await;
    assert!(state(&service).await.error.is_none());
    assert_eq!(mock.count.load(Ordering::Relaxed), 4);
    let saved = super::super::session::Store::new(home.path(), home.path())
        .load(None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        saved
            .messages
            .iter()
            .filter(|message| message.role == "tool")
            .count(),
        1
    );
    assert_eq!(
        std::fs::read_to_string(home.path().join("created.txt")).unwrap(),
        "hello"
    );
    assert!(!home.path().join("should-not-run.txt").exists());
    let requests = mock.requests.lock().await;
    assert!(requests[1..].windows(2).all(|pair| pair[0] == pair[1]));
    drop(requests);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}
