use super::*;
use crate::core::{auth, config, session::Store, test_support::configured_home};
use axum::{Router, body::Body, http::HeaderMap, routing::post};
use serde_json::Value;
use std::{path::Path, time::Duration};

mod runtime_notice_tests;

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
async fn fixture(home: &Path, app: Router, subscription: bool) -> Fixture {
    let (_, models) = config::load(home).await.unwrap();
    let mut selection = models
        .select(
            &config::Config::default(),
            auth::PROVIDER,
            "gpt-5.5",
            Some("minimal"),
        )
        .unwrap();
    let mut provider = models.providers[auth::PROVIDER].clone();
    if !subscription {
        selection.provider = "openai-responses".into();
        selection.model.id = "gpt-5".into();
        provider.rig_provider = Some("openai".into());
        provider.api = "openai-responses".into();
        provider.api_key = Some("test-key".into());
        provider.auth_path = None;
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    provider.base_url = format!(
        "http://{}{}",
        listener.local_addr().unwrap(),
        if subscription { "/codex" } else { "" }
    );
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
fn cache(path: &Path, account: &str) {
    std::fs::write(
        path,
        serde_json::to_vec(&json!({
            "access_token":format!("access-{account}"),"refresh_token":"private-refresh",
            "account_id":account,"expires_at":now() / 1000 + 3600
        }))
        .unwrap(),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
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
        let fixture = fixture(home.path(), app, false).await;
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
async fn cache_switch_during_generation_cannot_relabel_or_replay_another_accounts_state() {
    let home = configured_home();
    config::load(home.path()).await.unwrap();
    let path = auth::path(home.path());
    cache(&path, "account-b");
    let requests = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let captured = requests.clone();
    let cache_path = path.clone();
    let app = Router::new().route(
        "/codex/responses",
        post(
            move |headers: HeaderMap, axum::Json(body): axum::Json<Value>| {
                let requests = captured.clone();
                let path = cache_path.clone();
                async move {
                    let mut requests = requests.lock().await;
                    let index = requests.len();
                    requests.push((headers["authorization"].to_str().unwrap().into(), body));
                    if index == 1 {
                        // The request was sent with account A; another login replaces the
                        // cache before its response is consumed and persisted.
                        cache(&path, "account-b");
                    }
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
    let fixture = fixture(home.path(), app, true).await;
    let mut session = Session::new(home.path(), &fixture.selection, "instructions".into());
    for account in ["account-b", "account-a", "account-b"] {
        cache(&path, account);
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
        let fixture = fixture(home.path(), app, false).await;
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
        let fixture = fixture(home.path(), app, false).await;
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
        let fixture = fixture(home.path(), app, false).await;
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
    let fixture = fixture(home.path(), app, false).await;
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
async fn authentication_timeout_and_cancellation_leave_locked_cache_unchanged() {
    let home = configured_home();
    config::load(home.path()).await.unwrap();
    let path = auth::path(home.path());
    cache(&path, "account-a");
    let before = std::fs::read(&path).unwrap();
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))
        .unwrap();
    lock.lock().unwrap();
    let fixture = fixture(home.path(), Router::new(), true).await;
    let client = reqwest::Client::new();
    for cancelled in [false, true] {
        let cancel = CancellationToken::new();
        let operation = stream_response(
            &client,
            &fixture.provider,
            title_request("title", &fixture.selection, &fixture.provider),
            timeouts(if cancelled { 2000 } else { 50 }, None),
            &cancel,
            |_| async { Ok(()) },
        );
        let cancel_operation = async {
            if cancelled {
                tokio::time::sleep(Duration::from_millis(20)).await;
                cancel.cancel();
            }
        };
        let (result, _) = tokio::join!(
            tokio::time::timeout(Duration::from_secs(1), operation),
            cancel_operation
        );
        let error = result.unwrap().unwrap_err().to_string();
        assert!(
            error.contains(if cancelled {
                "Generation cancelled"
            } else {
                "Authentication timed out"
            }),
            "{error}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}

/// Codex identity headers must match the body's `prompt_cache_key`, including
/// `session-id` and `x-client-request-id` as well as Rig's `session_id`.
#[tokio::test]
async fn chatgpt_requests_pin_one_prompt_cache_scope_per_conversation() {
    let home = configured_home();
    config::load(home.path()).await.unwrap();
    cache(&auth::path(home.path()), "account-a");
    let requests = Arc::new(Mutex::new(Vec::<(HeaderMap, Value)>::new()));
    let captured = requests.clone();
    let app = Router::new().route(
        "/codex/responses",
        post(
            move |headers: HeaderMap, axum::Json(body): axum::Json<Value>| {
                let captured = captured.clone();
                async move {
                    captured.lock().await.push((headers, body));
                    let event = completed(vec![answer("answer", "done")]);
                    ([("content-type", "text/event-stream")], sse(&[event]))
                }
            },
        ),
    );
    let fixture = fixture(home.path(), app, true).await;
    assert_eq!(fixture.provider.api, "openai-codex-responses");
    let store = Store::new(home.path(), home.path());
    let mut session = Session::new(home.path(), &fixture.selection, "instructions".into());
    let first_id = session.id.clone();
    let mut expected_ids = Vec::new();
    for text in ["first", "second", "resumed", "new conversation"] {
        if text == "resumed" {
            session = store.load(Some(&first_id)).await.unwrap().unwrap();
            assert_eq!(session.id, first_id);
        } else if text == "new conversation" {
            session = Session::new(home.path(), &fixture.selection, "instructions".into());
            assert_ne!(session.id, first_id);
        }
        expected_ids.push(session.id.clone());
        let mut provider = fixture.provider.clone();
        if text == "new conversation" {
            // An explicitly supplied access token must pin the same header too.
            provider.api_key = Some("explicit-access-token".into());
        }
        session.messages.push(Message::user(text.into()));
        let output = Arc::new(Mutex::new(Message::assistant()));
        stream_response(
            &reqwest::Client::new(),
            &provider,
            request(&session, &fixture.selection, &provider),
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
        output.finished_at = Some(now());
        session.messages.push(output);
        store.save(&session).await.unwrap();
    }
    let requests = requests.lock().await;
    assert_eq!(requests.len(), 4);
    for ((headers, body), expected_id) in requests.iter().zip(&expected_ids) {
        for name in ["session_id", "session-id", "x-client-request-id"] {
            assert_eq!(headers[name], expected_id.as_str());
        }
        assert_eq!(body["prompt_cache_key"], json!(expected_id));
    }
}

/// Pinning a conversation's scope must not add a header to dialects that send
/// none of their own.
#[tokio::test]
async fn responses_requests_besides_chatgpt_carry_no_session_header() {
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
    let fixture = fixture(home.path(), app, false).await;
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
