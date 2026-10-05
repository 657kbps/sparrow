use super::*;
use axum::{Router, body::Body, http::StatusCode, routing::post};
use std::time::Duration;

async fn response(
    status: StatusCode,
    content_type: &'static str,
    body: String,
) -> (Provider, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = Provider {
        api: "openai-completions".into(),
        base_url: format!("http://{}", listener.local_addr().unwrap()),
        api_key: None,
        compat: Default::default(),
        models: vec![],
    };
    let app = Router::new().route(
        "/chat/completions",
        post(move || {
            let body = body.clone();
            async move { (status, [("content-type", content_type)], body) }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (provider, server)
}

async fn consume(provider: &Provider) -> Result<FinishReason> {
    stream(
        &reqwest::Client::new(),
        provider,
        empty_request(),
        Timeouts::new(Duration::from_secs(2)),
        &CancellationToken::new(),
        |_| async { Ok(()) },
    )
    .await
}

#[tokio::test]
async fn transport_errors_are_reported_without_echoing_provider_secrets() {
    for (status, kind, body, expected) in [
        (
            StatusCode::UNAUTHORIZED,
            "application/json",
            r#"{"error":"secret-token"}"#,
            "HTTP 401",
        ),
        (
            StatusCode::OK,
            "application/json",
            r#"{"error":"secret-token"}"#,
            "API returned an error",
        ),
        (
            StatusCode::OK,
            "text/event-stream",
            "data: {\"error\":\"secret-token\"}\n\n",
            "stream error",
        ),
        (
            StatusCode::OK,
            "application/json",
            "{secret-token",
            "Invalid model response",
        ),
        (
            StatusCode::OK,
            "text/event-stream",
            "data: {secret-token\n\n",
            "Invalid JSON",
        ),
        (
            StatusCode::OK,
            "application/json",
            "{\"choices\":[]}",
            "no assistant message",
        ),
        (
            StatusCode::OK,
            "text/event-stream",
            "data: [DONE]\n\n",
            "before completion",
        ),
    ] {
        let (provider, server) = response(status, kind, body.into()).await;
        let error = consume(&provider).await.unwrap_err();
        server.abort();
        let _ = server.await;
        let details = format!("{error:#}");
        assert!(details.contains(expected), "{details}");
        assert!(!details.contains("secret-token"), "{details}");
    }
}

#[tokio::test]
async fn truncated_http_bodies_preserve_network_causes() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    for streaming in [false, true] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let provider = Provider {
            api: "openai-completions".into(),
            base_url: format!("http://{}", listener.local_addr().unwrap()),
            api_key: None,
            compat: Default::default(),
            models: vec![],
        };
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            assert!(socket.read(&mut request).await.unwrap() > 0);
            let (kind, body) = if streaming {
                (
                    "text/event-stream",
                    "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
                )
            } else {
                ("application/json", "{\"choices\":[")
            };
            // EOF before Content-Length is fulfilled causes a real HTTP body error.
            socket.write_all(format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len() + 32,
            ).as_bytes()).await.unwrap();
            socket.shutdown().await.unwrap();
        });
        let error = tokio::time::timeout(Duration::from_secs(3), consume(&provider))
            .await
            .unwrap()
            .unwrap_err();
        server.await.unwrap();
        let details = crate::logging::error(&error);
        assert!(
            details.contains("Failed to read model response body"),
            "{details}"
        );
        assert!(
            details.contains("error decoding response body"),
            "{details}"
        );
        assert!(
            details.contains("end of file")
                || details.contains("incomplete")
                || details.contains("closed"),
            "{details}"
        );
        if streaming {
            assert!(
                details.starts_with("Invalid model event stream: Model stream read failed:"),
                "{details}"
            );
        }
        assert!(!details.contains("partial"), "{details}");
    }
}

#[tokio::test]
async fn connection_failures_keep_causes_but_do_not_echo_request_urls() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = Provider {
        api: "openai-completions".into(),
        base_url: format!(
            "http://{}/private-url-secret",
            listener.local_addr().unwrap()
        ),
        api_key: None,
        compat: Default::default(),
        models: vec![],
    };
    drop(listener);
    let error = consume(&provider).await.unwrap_err();
    let details = crate::logging::error(&error);
    assert!(details.starts_with("Model connection failed:"), "{details}");
    assert!(details.contains("Connection refused"), "{details}");
    assert!(!details.contains("private-url-secret"), "{details}");
    assert!(!details.contains("http://"), "{details}");
}

#[tokio::test]
async fn large_responses_are_not_size_capped() {
    // One long turn may stream far more wire bytes than it produces text, and a
    // single frame may carry a large tool call. Only the idle timeout ends a
    // response, never the former 8 MiB body or 2 MiB event thresholds.
    let sse = format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        json!({"choices":[{"delta":{"reasoning_content":"x".repeat(9 * 1024 * 1024)}}]}),
        json!({"choices":[{"delta":{"content":""},"finish_reason":"stop"}]})
    );
    let (provider, server) = response(StatusCode::OK, "text/event-stream", sse).await;
    assert_eq!(consume(&provider).await.unwrap(), FinishReason::Stop);
    server.abort();
    let _ = server.await;
    let json_body = json!({"choices":[{"message":{"content":"x".repeat(9 * 1024 * 1024)},"finish_reason":"stop"}]}).to_string();
    let (provider, server) = response(StatusCode::OK, "application/json", json_body).await;
    assert_eq!(consume(&provider).await.unwrap(), FinishReason::Stop);
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn stalled_responses_abort_after_the_idle_timeout() {
    use futures_util::StreamExt;

    for kind in ["text/event-stream", "application/json"] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let provider = Provider {
            api: "openai-completions".into(),
            base_url: format!("http://{}", listener.local_addr().unwrap()),
            api_key: None,
            compat: Default::default(),
            models: vec![],
        };
        let app = Router::new().route(
            "/chat/completions",
            post(move || async move {
                let first = futures_util::stream::once(async move {
                    Ok::<_, std::io::Error>(r#"data: {"choices":["#.to_string())
                });
                (
                    [("content-type", kind)],
                    Body::from_stream(first.chain(futures_util::stream::pending())),
                )
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let error = stream(
            &reqwest::Client::new(),
            &provider,
            empty_request(),
            Timeouts {
                response: Duration::from_secs(2),
                idle: Some(Duration::from_millis(100)),
            },
            &CancellationToken::new(),
            |_| async { Ok(()) },
        )
        .await
        .unwrap_err();
        server.abort();
        let _ = server.await;
        let details = format!("{error:#}");
        assert!(details.contains("idle timeout"), "{details}");
        assert!(details.contains("no data received for 100ms"), "{details}");
        assert!(is_network_error(&error), "{details}");
    }
}

#[tokio::test]
async fn usage_after_finish_and_interleaved_tool_fragments_are_preserved() {
    let chunks = [
        json!({"choices":[{"delta":{"tool_calls":[
            {"index":0,"id":"first","function":{"name":"read","arguments":"{\"path\":"}},
            {"index":1,"id":"second","function":{"name":"bash","arguments":"{\"command\":"}}
        ]}}]}),
        json!({"choices":[{"delta":{"tool_calls":[
            {"index":1,"function":{"arguments":"\"pwd\"}"}},
            {"index":0,"function":{"arguments":"\"file\"}"}}
        ]},"finish_reason":"tool_calls"}]}),
        json!({"choices":[],"usage":{"prompt_tokens":20,"completion_tokens":7}}),
    ];
    let body = chunks
        .iter()
        .map(|v| format!("data: {v}\n\n"))
        .collect::<String>()
        + "data: [DONE]\n\n";
    let (provider, server) = response(StatusCode::OK, "text/event-stream", body).await;
    let message = Arc::new(Mutex::new(Message::assistant()));
    let result = stream(
        &reqwest::Client::new(),
        &provider,
        empty_request(),
        Timeouts::new(Duration::from_secs(2)),
        &CancellationToken::new(),
        |chunk| {
            let message = message.clone();
            async move { apply_event(&mut *message.lock().await, &chunk) }
        },
    )
    .await;
    server.abort();
    let _ = server.await;
    assert_eq!(result.unwrap(), FinishReason::ToolCalls);
    let message = message.lock().await;
    assert_eq!(message.tokens, Some(27));
    assert_eq!(message.calls.len(), 2);
    assert_eq!(message.calls[0].id, "first");
    assert_eq!(message.calls[0].arguments, r#"{"path":"file"}"#);
    assert_eq!(message.calls[1].id, "second");
    assert_eq!(message.calls[1].arguments, r#"{"command":"pwd"}"#);
}

#[tokio::test]
async fn waiting_for_response_headers_obeys_deadline_and_cancellation() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = Provider {
        api: "openai-completions".into(),
        base_url: format!("http://{}", listener.local_addr().unwrap()),
        api_key: None,
        compat: Default::default(),
        models: vec![],
    };
    let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
    let app = Router::new().route(
        "/chat/completions",
        post(move || {
            let sent = sent.clone();
            async move {
                sent.send(()).unwrap();
                std::future::pending::<()>().await;
                "unreachable"
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    for cancellation in [false, true] {
        let cancel = CancellationToken::new();
        let client = reqwest::Client::new();
        let operation = stream(
            &client,
            &provider,
            empty_request(),
            if cancellation {
                Timeouts::new(Duration::from_secs(30))
            } else {
                Timeouts::new(Duration::from_millis(100))
            },
            &cancel,
            |_| async { Ok(()) },
        );
        let controller = async {
            received.recv().await.unwrap();
            if cancellation {
                cancel.cancel();
            }
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(operation, controller)
        })
        .await
        .unwrap();
        let error = result.unwrap_err().to_string();
        assert!(
            error.contains(if cancellation {
                "cancelled"
            } else {
                "timed out"
            }),
            "{error}"
        );
    }
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn response_bodies_can_outlive_initial_timeout_and_remain_cancellable() {
    for streaming in [false, true] {
        for cancel_body in [false, true] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let provider = Provider {
                api: "openai-completions".into(),
                base_url: format!("http://{}", listener.local_addr().unwrap()),
                api_key: None,
                compat: Default::default(),
                models: vec![],
            };
            let (release, receive) = tokio::sync::oneshot::channel::<()>();
            let receive = Arc::new(Mutex::new(Some(receive)));
            let app = Router::new().route(
                "/chat/completions",
                post(move || {
                    let receive = receive.clone();
                    async move {
                        let receive = receive.lock().await.take().unwrap();
                        let body = futures_util::stream::once(async move {
                            let _ = receive.await;
                            let message = json!({"content":"delayed reply"});
                            let body = if streaming {
                                format!(
                                    "data: {}\n\ndata: [DONE]\n\n",
                                    json!({"choices":[{"delta":message,"finish_reason":"stop"}]})
                                )
                            } else {
                                json!({"choices":[{"message":message,"finish_reason":"stop"}]})
                                    .to_string()
                            };
                            Ok::<_, std::io::Error>(body)
                        });
                        (
                            [(
                                "content-type",
                                if streaming {
                                    "text/event-stream"
                                } else {
                                    "application/json"
                                },
                            )],
                            Body::from_stream(body),
                        )
                    }
                }),
            );
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let cancel = CancellationToken::new();
            let client = reqwest::Client::new();
            let message = Arc::new(Mutex::new(Message::assistant()));
            let operation = stream(
                &client,
                &provider,
                empty_request(),
                Timeouts::new(Duration::from_millis(500)),
                &cancel,
                |chunk| {
                    let message = message.clone();
                    async move { apply_event(&mut *message.lock().await, &chunk) }
                },
            );
            tokio::pin!(operation);
            // No body bytes (not even an SSE heartbeat) arrive before the
            // initial deadline. Headers alone must disarm that deadline.
            tokio::select! {
                result = &mut operation => panic!("body ended prematurely: {result:?}"),
                _ = tokio::time::sleep(Duration::from_millis(750)) => {}
            }
            if cancel_body {
                cancel.cancel();
            } else {
                release.send(()).unwrap();
            }
            let result = tokio::time::timeout(Duration::from_secs(2), &mut operation)
                .await
                .unwrap();
            server.abort();
            let _ = server.await;
            if cancel_body {
                assert!(result.unwrap_err().to_string().contains("cancelled"));
                assert!(message.lock().await.text.is_empty());
            } else {
                assert_eq!(result.unwrap(), FinishReason::Stop);
                assert_eq!(message.lock().await.text, "delayed reply");
            }
        }
    }
}

#[tokio::test]
async fn responses_completion_drains_delayed_http_tail_without_decoding_it() {
    use futures_util::StreamExt;
    use std::sync::atomic::{AtomicBool, Ordering};

    for tail_mode in ["eof", "open", "error", "cancel"] {
        let open_tail = matches!(tail_mode, "open" | "cancel");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let provider = Provider {
            api: "openai-responses".into(),
            base_url: format!("http://{}", listener.local_addr().unwrap()),
            api_key: None,
            compat: Default::default(),
            models: vec![],
        };
        let drained = Arc::new(AtomicBool::new(false));
        let observed = drained.clone();
        let app = Router::new().route(
            "/responses",
            post(move || {
                let observed = observed.clone();
                async move {
                    let first = futures_util::stream::once(async {
                        Ok::<_, std::io::Error>(format!(
                            "data: {}\n\n",
                            json!({"type":"response.completed","response":{
                                "status":"completed","output":[{"type":"message",
                                    "role":"assistant","id":"msg","content":[{
                                        "type":"output_text","text":"done"
                                    }]}],"usage":{"total_tokens":7}
                            }})
                        ))
                    });
                    let tail = futures_util::stream::once(async move {
                        if open_tail {
                            std::future::pending::<()>().await;
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        observed.store(true, Ordering::Relaxed);
                        if tail_mode == "error" {
                            return Err(std::io::Error::other("gateway tail failed"));
                        }
                        // Neither a duplicate completion nor a gateway diagnostic
                        // after completion may alter the finished model response.
                        Ok::<_, std::io::Error>(
                            "data: {\"type\":\"response.failed\"}\n\ndata: [DONE]\n\n".into(),
                        )
                    });
                    (
                        [("content-type", "text/event-stream")],
                        Body::from_stream(first.chain(tail)),
                    )
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let message = Arc::new(Mutex::new(Message::assistant()));
        let cancel = CancellationToken::new();
        let result = tokio::time::timeout(
            if tail_mode == "cancel" {
                Duration::from_millis(500)
            } else {
                Duration::from_secs(3)
            },
            stream(
                &reqwest::Client::new(),
                &provider,
                empty_request(),
                Timeouts::new(Duration::from_secs(2)),
                &cancel,
                |event| {
                    let message = message.clone();
                    let cancel = cancel.clone();
                    async move {
                        apply_event(&mut *message.lock().await, &event)?;
                        if tail_mode == "cancel" && matches!(event, StreamEvent::Finish(_)) {
                            cancel.cancel();
                        }
                        Ok(())
                    }
                },
            ),
        )
        .await
        .unwrap();
        server.abort();
        let _ = server.await;
        if tail_mode == "cancel" {
            assert!(result.unwrap_err().to_string().contains("cancelled"));
        } else {
            assert_eq!(result.unwrap(), FinishReason::Stop);
        }
        assert_eq!(drained.load(Ordering::Relaxed), !open_tail);
        let message = message.lock().await;
        assert_eq!(message.text, "done");
        assert_eq!(message.tokens, Some(7));
    }
}

#[tokio::test]
async fn titles_require_a_normal_finish_reason_for_both_transports() {
    let models: crate::core::config::Models =
        serde_json::from_str(include_str!("../../assets/models.example.json")).unwrap();
    let selection = Selection {
        provider: "deepseek".into(),
        model: models.providers["deepseek"].models[0].clone(),
        thinking: "off".into(),
    };
    for streaming in [false, true] {
        for reason in ["unexpected", "error", "length", "content_filter", "stop"] {
            let (kind, body) = if streaming {
                (
                    "text/event-stream",
                    format!(
                        "data: {}\n\ndata: [DONE]\n\n",
                        json!({"choices":[{"delta":{"content":"Candidate title"},"finish_reason":reason}]})
                    ),
                )
            } else {
                ("application/json", json!({"choices":[{"message":{"content":"Candidate title"},"finish_reason":reason}]}).to_string())
            };
            let (provider, server) = response(StatusCode::OK, kind, body).await;
            let result = crate::core::title::generate(
                &reqwest::Client::new(),
                &provider,
                &selection,
                "goal",
                Timeouts::new(Duration::from_secs(2)),
                &CancellationToken::new(),
            )
            .await;
            server.abort();
            let _ = server.await;
            if reason == "stop" {
                assert_eq!(result.unwrap(), "Candidate title");
            } else {
                assert!(result.is_err(), "accepted {reason} (streaming={streaming})");
            }
        }
    }
}

#[test]
fn invalid_tool_indices_are_rejected() {
    let mut message = Message::assistant();
    assert!(
        apply_chat_payload(
            &mut message,
            &json!({"choices":[{"delta":{"tool_calls":[{"index":128}]}}]})
        )
        .is_err()
    );
}
