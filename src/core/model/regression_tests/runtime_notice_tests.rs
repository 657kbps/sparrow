//! Cache-sensitive runtime feedback must remain a suffix in the actual wire body.
use super::*;

fn text_parts(content: &Value) -> Vec<Value> {
    match content {
        Value::String(text) => vec![json!({"type":"text", "text":text})],
        Value::Array(parts) => parts.clone(),
        _ => panic!("expected message content"),
    }
}

fn assert_tail_only(history: &[Value], actual: &[Value], notice: &str, api: &str) {
    if actual.len() == history.len() + 1 {
        assert_eq!(&actual[..history.len()], history, "{api}: existing input");
        let tail = actual.last().unwrap();
        assert_eq!(tail["role"], "user", "never system/developer");
        assert!(tail.to_string().contains(notice));
    } else {
        // Rig coalesces adjacent user messages. Chat also serializes a single
        // text part as a string, but multiple parts as an array. Compare the
        // exact content parts, not these equivalent JSON envelopes: all prior
        // messages and all prior parts must survive unchanged and in order.
        assert_eq!(actual.len(), history.len(), "{api}: merged user tail");
        let end = history.len() - 1;
        assert_eq!(&actual[..end], &history[..end], "{api}: prior messages");
        let mut before = history[end].clone();
        let mut after = actual[end].clone();
        let before_parts = text_parts(
            before
                .as_object_mut()
                .unwrap()
                .remove("content")
                .as_ref()
                .unwrap(),
        );
        let after_parts = text_parts(
            after
                .as_object_mut()
                .unwrap()
                .remove("content")
                .as_ref()
                .unwrap(),
        );
        assert_eq!(before["role"], "user", "only the final user may merge");
        assert_eq!(before, after, "{api}: final envelope except content");
        assert_eq!(after_parts.len(), before_parts.len() + 1, "{api}");
        assert_eq!(
            &after_parts[..before_parts.len()],
            &before_parts,
            "{api}: prior content parts"
        );
        assert_eq!(
            after_parts.last().unwrap(),
            &json!({"type":"text", "text":notice})
        );
    }
}

#[tokio::test]
async fn runtime_notices_preserve_provider_system_tools_identity_and_history_prefix() {
    for api in [
        "openai-completions",
        "openai-responses",
        "openai-codex-responses",
    ] {
        let home = configured_home();
        config::load(home.path()).await.unwrap();
        let subscription = api == "openai-codex-responses";
        let chat = api == "openai-completions";
        if subscription {
            cache(&auth::path(home.path()), "notice-test-account");
        }
        let requests = Arc::new(Mutex::new(Vec::<(HeaderMap, Value)>::new()));
        let captured = requests.clone();
        let route = if chat {
            "/chat/completions"
        } else if subscription {
            "/codex/responses"
        } else {
            "/responses"
        };
        let app = Router::new().route(
            route,
            post(
                move |headers: HeaderMap, axum::Json(body): axum::Json<Value>| {
                    let captured = captured.clone();
                    async move {
                        captured.lock().await.push((headers, body));
                        let text = if chat {
                            let delta = json!({"choices":[{"index":0,"delta":{"content":"done"}}]});
                            let finish =
                                json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]});
                            format!("data: {delta}\n\ndata: {finish}\n\ndata: [DONE]\n\n")
                        } else {
                            sse(&[completed(vec![answer("answer", "done")])])
                        };
                        ([("content-type", "text/event-stream")], text)
                    }
                },
            ),
        );
        let fixture = fixture(home.path(), app, subscription).await;
        let mut provider = fixture.provider.clone();
        provider.api = api.into();
        let mut session = Session::new(home.path(), &fixture.selection, "original policy".into());
        session
            .messages
            .push(Message::user("earlier request".into()));
        session.sync_instructions("EXPLICIT_LATEST_POLICY".into());
        session.messages.push(Message {
            text: "earlier reply".into(),
            finished_at: Some(now()),
            ..Message::assistant()
        });
        session
            .messages
            .push(Message::user("current request".into()));
        let notices = [
            None,
            Some("RUNTIME_NOTICE_A"),
            Some("RUNTIME_NOTICE_B_CHANGED"),
            None,
        ];
        let client = reqwest::Client::new();
        // Natural request boundaries include a new user turn, an assistant
        // continuation, and tool results. None may move runtime state to system.
        for ending in ["user", "assistant", "tool"] {
            for notice in notices {
                let mut request = request(&session, &fixture.selection, &provider);
                if ending != "user" {
                    request.inputs.push(Input::Assistant {
                        text: "continuation".into(),
                        reasoning: String::new(),
                        state: None,
                        calls: if ending == "tool" {
                            vec![ToolCall {
                                id: "read-call".into(),
                                name: "read".into(),
                                arguments: "{\"path\":\"fixture.rs\"}".into(),
                            }]
                        } else {
                            vec![]
                        },
                    });
                }
                if ending == "tool" {
                    request.inputs.push(Input::ToolResult {
                        id: "read-call".into(),
                        text: "fixture output".into(),
                        structured: None,
                        images: vec![],
                        is_error: false,
                    });
                }
                if let Some(notice) = notice {
                    request.inputs.push(Input::RuntimeNotice {
                        text: notice.into(),
                    });
                }
                stream_response(
                    &client,
                    &provider,
                    request,
                    timeouts(2000, Some(2000)),
                    &CancellationToken::new(),
                    |_| async { Ok(()) },
                )
                .await
                .unwrap();
            }
            let mut requests = requests.lock().await;
            assert_eq!(requests.len(), notices.len(), "{api}/{ending}");
            let field = if chat { "messages" } else { "input" };
            let baseline = &requests[0].1;
            let history = baseline[field].as_array().unwrap();
            assert!(!history.is_empty(), "{api}");
            for ((headers, body), notice) in requests.iter().zip(notices) {
                let mut stable = body.clone();
                stable.as_object_mut().unwrap().remove(field);
                let mut expected = baseline.clone();
                expected.as_object_mut().unwrap().remove(field);
                assert_eq!(
                    stable, expected,
                    "{api}: system, catalog, options and cache key"
                );
                assert_eq!(body["prompt_cache_key"], session.id);
                let actual = body[field].as_array().unwrap();
                if let Some(notice) = notice {
                    assert_tail_only(history, actual, notice, api);
                    assert!(!body["instructions"].to_string().contains(notice));
                } else {
                    assert_eq!(
                        body, baseline,
                        "{api}: removal restores identical base request"
                    );
                }
                if subscription {
                    for name in ["session_id", "session-id", "x-client-request-id"] {
                        assert_eq!(headers[name], session.id.as_str());
                    }
                }
            }
            requests.clear();
        }
    }
}
