use super::*;
use crate::core::{service::Response, session::Session};
use axum::{
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, Uri},
    response::Response as HttpResponse,
};
use serde_json::Value;
use std::{convert::Infallible, sync::atomic::AtomicUsize};
use std::{
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

struct Mock {
    requests: Mutex<Vec<(String, String, Value)>>,
    main_calls: AtomicUsize,
    auxiliary_calls: AtomicUsize,
    waiting: AtomicUsize,
    cancelled: AtomicUsize,
    permits: tokio::sync::Semaphore,
    outcome: AtomicUsize,
    tool_first: bool,
    fail_main: AtomicBool,
    block_main: AtomicBool,
    main_permits: tokio::sync::Semaphore,
}
struct StreamGuard {
    mock: Arc<Mock>,
    complete: bool,
}
impl Drop for StreamGuard {
    fn drop(&mut self) {
        if !self.complete {
            self.mock.cancelled.fetch_add(1, Ordering::Relaxed);
        }
    }
}
async fn model_mock(
    State(mock): State<Arc<Mock>>,
    uri: Uri,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> HttpResponse {
    mock.requests.lock().await.push((
        uri.path().into(),
        headers
            .get("authorization")
            .unwrap()
            .to_str()
            .unwrap()
            .into(),
        body.clone(),
    ));
    if body["model"] == "title" {
        mock.auxiliary_calls.fetch_add(1, Ordering::Relaxed);
        let guard = StreamGuard {
            mock,
            complete: false,
        };
        let stream = futures_util::stream::unfold((guard, 0), |(mut guard, phase)| async move {
            let chunk = match phase {
                0 => {
                    let data = json!({"choices":[{"delta":{
                        "reasoning_content":"auxiliary private reasoning",
                        "content":if guard.mock.outcome.load(Ordering::Relaxed) == 5 { "partial title must be discarded" } else { "" }
                    }}]});
                    format!("data: {data}\n\n")
                }
                1 => {
                    guard.mock.waiting.fetch_add(1, Ordering::Relaxed);
                    guard.mock.permits.acquire().await.unwrap().forget();
                    let data = match guard.mock.outcome.load(Ordering::Relaxed) {
                        1 => json!({"choices":[{"delta":{"content":"  "},"finish_reason":"stop"}]}),
                        2 => json!({"error":{"message":"provider failure"}}),
                        3 => {
                            json!({"choices":[{"delta":{"tool_calls":[{"function":{"name":"write","arguments":"{}"}}]},"finish_reason":"tool_calls"}]})
                        }
                        4 => {
                            json!({"choices":[{"delta":{"content":"unfinished"},"finish_reason":"length"}]})
                        }
                        _ => {
                            json!({"choices":[{"delta":{"content":"\"修复首轮请求问题\""},"finish_reason":"stop"}],"usage":{"total_tokens":999}})
                        }
                    };
                    guard.complete = true;
                    format!("data: {data}\n\ndata: [DONE]\n\n")
                }
                _ => return None,
            };
            Some((Ok::<_, Infallible>(Bytes::from(chunk)), (guard, phase + 1)))
        });
        return HttpResponse::builder()
            .header("content-type", "text/event-stream")
            .body(Body::from_stream(stream))
            .unwrap();
    }
    let count = mock.main_calls.fetch_add(1, Ordering::Relaxed);
    if mock.block_main.load(Ordering::Relaxed) {
        mock.main_permits.acquire().await.unwrap().forget();
    }
    if mock.fail_main.load(Ordering::Relaxed) {
        return HttpResponse::builder()
            .status(503)
            .body(Body::empty())
            .unwrap();
    }
    let message = if mock.tool_first && count == 0 {
        json!({"reasoning_content":"hidden main reasoning", "content":"intermediate planning text", "tool_calls":[{"index":0,"id":"call-1","type":"function","function":{"name":"write","arguments":"{\"path\":\"created.txt\",\"content\":\"private tool output\"}"}}]})
    } else {
        json!({"content":"首轮最终回复", "reasoning_content":"hidden main reasoning"})
    };
    let payload = json!({"choices":[{"delta":message,"finish_reason":if mock.tool_first && count == 0 { "tool_calls" } else { "stop" }}],"usage":{"total_tokens":40}});
    HttpResponse::builder()
        .header("content-type", "text/event-stream")
        .body(Body::from(format!("data: {payload}\n\ndata: [DONE]\n\n")))
        .unwrap()
}
struct Fixture {
    home: tempfile::TempDir,
    service: Service,
    mock: Arc<Mock>,
    server: tokio::task::JoinHandle<()>,
}
impl Fixture {
    async fn new(auxiliary: Option<&str>, tool_first: bool, permits: usize) -> Self {
        let home = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let mock = Arc::new(Mock {
            requests: Mutex::new(vec![]),
            main_calls: AtomicUsize::new(0),
            auxiliary_calls: AtomicUsize::new(0),
            waiting: AtomicUsize::new(0),
            cancelled: AtomicUsize::new(0),
            permits: tokio::sync::Semaphore::new(permits),
            outcome: AtomicUsize::new(0),
            tool_first,
            fail_main: AtomicBool::new(false),
            block_main: AtomicBool::new(false),
            main_permits: tokio::sync::Semaphore::new(0),
        });
        let app = axum::Router::new()
            .route("/main/v1/chat/completions", axum::routing::post(model_mock))
            .route("/aux/v1/chat/completions", axum::routing::post(model_mock))
            .with_state(mock.clone());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let directory = home.path().join(".config/sparrow");
        tokio::fs::create_dir_all(&directory).await.unwrap();
        tokio::fs::write(
            directory.join("config.json"),
            serde_json::to_vec(&json!({
                "defaultModel":"main/agent/high",
                "auxiliaryModel":auxiliary, "defaultThinkingLevels":{"aux/title":"max"},
                "compaction":{"enabled":false, "keepRecentTokens":1}
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        tokio::fs::write(directory.join("models.json"), serde_json::to_vec(&json!({"providers":{
            "main":{"api":"openai-completions", "baseUrl":format!("{url}/main/v1"), "apiKey":"main-test-key",
                "models":[{"id":"agent","name":"Main", "reasoning":true,"contextWindow":100000,"maxTokens":4096}]},
            "aux":{"api":"openai-completions", "baseUrl":format!("{url}/aux/v1"), "apiKey":"aux-test-key",
                "models":[{"id":"title","name":"Title display name", "reasoning":true,"contextWindow":100000,"maxTokens":4096}]}
        }})).unwrap()).await.unwrap();
        tokio::fs::write(directory.join("AGENTS.md"), "private project instructions")
            .await
            .unwrap();
        let service = Service::new(home.path().into(), home.path().into()).unwrap();
        service.call("agent.initialize", json!({})).await.unwrap();
        Self {
            home,
            service,
            mock,
            server,
        }
    }
    async fn prompt(&self, text: &str) {
        self.service
            .call("agent.prompt", json!({"text":text}))
            .await
            .unwrap();
        self.finished_turn().await;
    }
    async fn finished_turn(&self) {
        let mut changes = self.service.subscribe();
        // Retryable provider responses can spend 3.5s in bounded backoff.
        tokio::time::timeout(Duration::from_secs(10), async {
            while self.service.state().await.unwrap().busy {
                changes.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
    }
    async fn title_before_main_reply(&self) {
        self.mock.block_main.store(true, Ordering::Relaxed);
        // Submit directly: prompt() would wait for the blocked conversation turn.
        self.service
            .call("agent.prompt", json!({"text":"请修复请求问题"}))
            .await
            .unwrap();
        self.wait_count(&self.mock.main_calls, 1).await;
        self.wait_count(&self.mock.waiting, 1).await;
        self.mock.permits.add_permits(1);
        self.finished_titles().await;

        let state = self.service.state().await.unwrap();
        assert!(state.busy, "the main model must still be blocked");
        assert_eq!(state.session_title, "修复首轮请求问题");
        assert_eq!(state.error, None);
        let saved = self.saved(None).await;
        assert_eq!(saved.title.as_deref(), Some("修复首轮请求问题"));
        assert_eq!(saved.first_user_message(), Some("请修复请求问题"));
        assert!(
            saved
                .messages
                .iter()
                .all(|message| message.text != "首轮最终回复")
        );
        let requests = self.mock.requests.lock().await;
        let body = &requests
            .iter()
            .find(|(_, _, body)| body["model"] == "title")
            .unwrap()
            .2;
        assert_eq!(titled_input(body), "请修复请求问题");
    }
    async fn wait_count(&self, counter: &AtomicUsize, expected: usize) {
        tokio::time::timeout(Duration::from_secs(3), async {
            while counter.load(Ordering::Relaxed) < expected {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .unwrap();
    }
    async fn finished_titles(&self) {
        tokio::time::timeout(Duration::from_secs(3), async {
            while !self.service.shared.titles.jobs.lock().await.is_empty() {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .unwrap();
    }
    async fn saved(&self, id: Option<&str>) -> Session {
        Store::new(self.home.path(), self.home.path())
            .load(id)
            .await
            .unwrap()
            .unwrap()
    }
    async fn stop(self) {
        self.service.close().await.unwrap();
        self.server.abort();
        let _ = self.server.await;
    }
}
fn titled_input(body: &Value) -> String {
    let content = body["messages"][1]["content"].as_str().unwrap();
    let start = content
        .strip_prefix("<user_message>\n")
        .unwrap_or_else(|| panic!("untagged title input: {content}"));
    let end = start
        .find("\n</user_message>")
        .unwrap_or_else(|| panic!("missing </user_message> tag: {content}"));
    assert!(
        content.contains("\n</user_message>\n\nSummarize the user message above"),
        "missing trailing instruction in title request: {content}"
    );
    start[..end].to_string()
}

#[tokio::test]
async fn title_is_saved_before_first_reply_and_survives_turn_completion() {
    let f = Fixture::new(Some("aux/title"), false, 0).await;
    f.title_before_main_reply().await;

    f.mock.main_permits.add_permits(1);
    f.finished_turn().await;
    let state = f.service.state().await.unwrap();
    assert!(!state.busy);
    assert_eq!(state.error, None);
    assert_eq!(state.session_title, "修复首轮请求问题");
    let saved = f.saved(None).await;
    assert_eq!(saved.title.as_deref(), Some("修复首轮请求问题"));
    assert_eq!(saved.first_user_message(), Some("请修复请求问题"));
    assert!(saved.messages.iter().any(|message| {
        message.role == "assistant"
            && message.text == "首轮最终回复"
            && message.finished_at.is_some()
    }));
    assert_eq!(f.mock.auxiliary_calls.load(Ordering::Relaxed), 1);
    f.stop().await;
}

#[tokio::test]
async fn title_is_saved_before_first_reply_and_survives_turn_cancellation() {
    let f = Fixture::new(Some("aux/title"), false, 0).await;
    f.title_before_main_reply().await;

    // No main permit is released: cancellation must not need a model reply.
    tokio::time::timeout(
        Duration::from_secs(3),
        f.service.call("agent.cancel", json!({})),
    )
    .await
    .unwrap()
    .unwrap();
    let state = f.service.state().await.unwrap();
    assert!(!state.busy);
    assert_eq!(state.error, None);
    assert_eq!(state.session_title, "修复首轮请求问题");
    let saved = f.saved(None).await;
    assert_eq!(saved.title.as_deref(), Some("修复首轮请求问题"));
    assert_eq!(saved.first_user_message(), Some("请修复请求问题"));
    assert!(
        saved
            .messages
            .iter()
            .all(|message| message.text != "首轮最终回复")
    );
    assert_eq!(f.mock.auxiliary_calls.load(Ordering::Relaxed), 1);
    f.stop().await;
}

#[tokio::test]
async fn title_uses_only_the_first_user_message_with_a_separate_tool_free_model() {
    let f = Fixture::new(Some("aux/title"), true, 0).await;
    let mut catalog = f.service.subscribe_catalog();
    f.prompt("请修复请求问题").await;
    f.wait_count(&f.mock.waiting, 1).await;
    let before = f.service.state().await.unwrap();
    let activity = f.saved(None).await.last_activity_at();
    assert_eq!(f.saved(None).await.title, None);
    assert!(!before.busy);
    let requests = f.mock.requests.lock().await;
    let (path, auth, body) = requests
        .iter()
        .find(|(_, _, body)| body["model"] == "title")
        .unwrap();
    assert_eq!(path, "/aux/v1/chat/completions");
    assert_eq!(auth, "Bearer aux-test-key");
    assert_eq!(body["reasoning_effort"], "none");
    assert_eq!(body["max_tokens"], 256);
    assert!(body.get("tools").is_none() && body.get("tool_choice").is_none());
    assert_eq!(body["messages"].as_array().unwrap().len(), 2);
    assert_eq!(titled_input(body), "请修复请求问题");
    assert!(
        body["messages"][0]["content"]
            .to_string()
            .contains("automated session title generator")
    );
    let wire = body.to_string();
    for excluded in [
        "hidden main reasoning",
        "intermediate planning text",
        "private tool output",
        "private project instructions",
        "tool_calls",
        "reasoning_content",
        "首轮最终回复",
    ] {
        assert!(
            !wire.contains(excluded),
            "{excluded} leaked into title input"
        );
    }
    drop(requests);
    f.service.call("agent.cancel", json!({})).await.unwrap();
    assert_eq!(f.service.shared.titles.jobs.lock().await.len(), 1);
    f.mock.permits.add_permits(1);
    tokio::time::timeout(Duration::from_secs(3), catalog.changed())
        .await
        .unwrap()
        .unwrap();
    f.finished_titles().await;
    let saved = f.saved(None).await;
    assert_eq!(saved.title.as_deref(), Some("修复首轮请求问题"));
    assert_eq!(saved.last_activity_at(), activity);
    let after = f.service.state().await.unwrap();
    assert_eq!(after.items, before.items);
    assert_eq!(after.session_title, "修复首轮请求问题");
    assert_ne!(after.revision, before.revision);
    assert_eq!(after.context_tokens, Some(40));
    assert_eq!(after.model_name, "Main");
    assert_eq!(after.thinking_level, "high");
    f.prompt("第二轮不需要新标题").await;
    assert_eq!(f.mock.auxiliary_calls.load(Ordering::Relaxed), 1);
    assert_eq!(
        f.saved(None).await.title.as_deref(),
        Some("修复首轮请求问题")
    );
    let id = saved.id;
    f.service.close().await.unwrap();
    let resumed = Service::new(f.home.path().into(), f.home.path().into()).unwrap();
    resumed
        .call("agent.initialize", json!({"resume":true}))
        .await
        .unwrap();
    assert_eq!(resumed.state().await.unwrap().session_id, id);
    assert_eq!(
        resumed.state().await.unwrap().session_title,
        "修复首轮请求问题"
    );
    assert!(resumed.shared.titles.jobs.lock().await.is_empty());
    resumed.close().await.unwrap();
    f.stop().await;
}

#[tokio::test]
async fn auxiliary_title_usage_does_not_make_compacted_context_known() {
    let f = Fixture::new(Some("aux/title"), false, 0).await;
    f.prompt("first user").await;
    f.wait_count(&f.mock.waiting, 1).await;
    f.service.call("agent.compact", json!({})).await.unwrap();
    let mut changes = f.service.subscribe();
    tokio::time::timeout(Duration::from_secs(3), async {
        while f.service.state().await.unwrap().busy {
            changes.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert_eq!(f.service.state().await.unwrap().context_tokens, None);
    f.mock.permits.add_permits(1);
    f.finished_titles().await;
    assert_eq!(f.service.state().await.unwrap().context_tokens, None);
    assert!(f.saved(None).await.title.is_some());
    f.stop().await;
}

#[tokio::test]
async fn switching_sessions_does_not_cancel_old_titles_or_change_latest_pointer() {
    let f = Fixture::new(Some("aux/title/medium"), false, 0).await;
    f.prompt("old session").await;
    f.wait_count(&f.mock.waiting, 1).await;
    let old = f.service.state().await.unwrap().session_id;
    f.service.call("session.new", json!({})).await.unwrap();
    f.prompt("new session").await;
    f.wait_count(&f.mock.waiting, 2).await;
    let new = f.service.state().await.unwrap().session_id;
    f.service
        .call("session.resume", json!({"id":old}))
        .await
        .unwrap();
    f.service
        .call("session.resume", json!({"id":new}))
        .await
        .unwrap();
    assert_eq!(
        f.mock.auxiliary_calls.load(Ordering::Relaxed),
        2,
        "resuming an in-flight title must not duplicate it"
    );
    f.prompt("keep this newer history").await;
    f.mock.permits.add_permits(1);
    tokio::time::timeout(Duration::from_secs(3), async {
        while f.saved(Some(&old)).await.title.is_none() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        f.saved(None).await.id,
        new,
        "old title must not become latest session"
    );
    assert_eq!(f.service.state().await.unwrap().session_id, new);
    let requests = f.mock.requests.lock().await;
    for (_, _, body) in requests
        .iter()
        .filter(|(_, _, body)| body["model"] == "title")
    {
        assert_eq!(body["reasoning_effort"], "medium");
        assert_eq!(body["max_tokens"], 1024);
    }
    drop(requests);
    f.mock.permits.add_permits(1);
    f.finished_titles().await;
    let saved = f.saved(None).await;
    assert_eq!(saved.id, new);
    assert_eq!(saved.title.as_deref(), Some("修复首轮请求问题"));
    assert!(
        saved
            .messages
            .iter()
            .any(|m| m.text == "keep this newer history")
    );
    if let Response::Sessions(sessions) = f.service.call("session.list", json!({})).await.unwrap() {
        assert_eq!(sessions.len(), 2);
        assert!(sessions.iter().all(|s| s.title == "修复首轮请求问题"));
    } else {
        panic!("Expected sessions");
    }
    f.stop().await;
}

#[tokio::test]
async fn exit_interrupts_titles_and_resume_retries_only_the_original_first_message() {
    let f = Fixture::new(Some("aux/title"), false, 0).await;
    f.mock.outcome.store(5, Ordering::Relaxed);
    f.prompt("original user message").await;
    f.wait_count(&f.mock.waiting, 1).await;
    let id = f.service.state().await.unwrap().session_id;
    f.prompt("later user message must not enter title").await;
    tokio::time::timeout(Duration::from_millis(500), f.service.close())
        .await
        .unwrap()
        .unwrap();
    assert!(f.service.shared.titles.jobs.lock().await.is_empty());
    assert_eq!(f.saved(Some(&id)).await.title, None);
    f.wait_count(&f.mock.cancelled, 1).await;
    f.mock.outcome.store(0, Ordering::Relaxed);
    let resumed = Service::new(f.home.path().into(), f.home.path().into()).unwrap();
    resumed
        .call("agent.initialize", json!({"resume":true}))
        .await
        .unwrap();
    f.wait_count(&f.mock.waiting, 2).await;
    assert_eq!(resumed.state().await.unwrap().session_id, id);
    assert!(!resumed.state().await.unwrap().busy);
    let requests = f.mock.requests.lock().await;
    let bodies: Vec<_> = requests
        .iter()
        .filter(|(_, _, b)| b["model"] == "title")
        .collect();
    assert_eq!(bodies.len(), 2);
    assert_eq!(titled_input(&bodies[0].2), titled_input(&bodies[1].2));
    assert!(!bodies[1].2.to_string().contains("later user message"));
    drop(requests);
    f.mock.permits.add_permits(1);
    tokio::time::timeout(Duration::from_secs(3), async {
        while !resumed.shared.titles.jobs.lock().await.is_empty() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        f.saved(Some(&id)).await.title.as_deref(),
        Some("修复首轮请求问题")
    );
    resumed.close().await.unwrap();
    f.stop().await;
}

#[tokio::test]
async fn reload_enabling_auxiliary_model_generates_missing_title_from_the_first_message_once() {
    for auxiliary in [None, Some("")] {
        let f = Fixture::new(auxiliary, false, 0).await;
        f.prompt("original first user").await;
        f.prompt("later user must not enter title").await;
        assert_eq!(f.mock.auxiliary_calls.load(Ordering::Relaxed), 0);
        let before = f.service.state().await.unwrap();
        let saved = f.saved(None).await;
        assert_eq!(saved.title, None);
        let path = f.home.path().join(".config/sparrow/config.json");
        let mut config: Value =
            serde_json::from_slice(&tokio::fs::read(&path).await.unwrap()).unwrap();
        config["auxiliaryModel"] = json!("aux/title");
        tokio::fs::write(&path, serde_json::to_vec(&config).unwrap())
            .await
            .unwrap();

        f.service.call("agent.reload", json!({})).await.unwrap();
        f.wait_count(&f.mock.waiting, 1).await;
        let after = f.service.state().await.unwrap();
        assert_eq!(after.session_id, before.session_id);
        assert!(!after.busy);
        assert_eq!(after.error, None);
        // Reloading again while the title is in flight must not duplicate it.
        f.service.call("agent.reload", json!({})).await.unwrap();
        assert_eq!(f.service.shared.titles.jobs.lock().await.len(), 1);
        assert_eq!(f.mock.auxiliary_calls.load(Ordering::Relaxed), 1);
        let requests = f.mock.requests.lock().await;
        let body = &requests
            .iter()
            .find(|(_, _, body)| body["model"] == "title")
            .unwrap()
            .2;
        assert_eq!(titled_input(body), "original first user");
        drop(requests);

        f.mock.permits.add_permits(1);
        f.finished_titles().await;
        let after = f.saved(None).await;
        assert_eq!(after.title.as_deref(), Some("修复首轮请求问题"));
        assert_eq!(
            serde_json::to_value(&after.messages).unwrap(),
            serde_json::to_value(&saved.messages).unwrap()
        );
        // An existing title must remain untouched by subsequent reloads.
        f.service.call("agent.reload", json!({})).await.unwrap();
        assert!(f.service.shared.titles.jobs.lock().await.is_empty());
        assert_eq!(f.mock.auxiliary_calls.load(Ordering::Relaxed), 1);
        assert_eq!(f.mock.main_calls.load(Ordering::Relaxed), 2);
        f.stop().await;
    }
}

#[tokio::test]
async fn reload_does_not_generate_titles_without_a_first_user_message_or_auxiliary_model() {
    for auxiliary in [None, Some("")] {
        let f = Fixture::new(auxiliary, false, 0).await;
        f.service.call("agent.reload", json!({})).await.unwrap();
        assert!(f.service.shared.titles.jobs.lock().await.is_empty());
        f.prompt("first user").await;
        f.service.call("agent.reload", json!({})).await.unwrap();
        assert!(f.service.shared.titles.jobs.lock().await.is_empty());
        assert_eq!(f.mock.auxiliary_calls.load(Ordering::Relaxed), 0);
        assert_eq!(f.saved(None).await.title, None);
        f.stop().await;
    }
    let f = Fixture::new(Some("aux/title"), false, 0).await;
    f.service.call("agent.reload", json!({})).await.unwrap();
    assert!(f.service.shared.titles.jobs.lock().await.is_empty());
    assert_eq!(f.mock.auxiliary_calls.load(Ordering::Relaxed), 0);
    f.stop().await;
}

#[tokio::test]
async fn reload_retries_a_failed_title_without_regenerating_the_conversation() {
    let f = Fixture::new(Some("aux/title"), false, 1).await;
    f.mock.outcome.store(2, Ordering::Relaxed);
    f.prompt("first user").await;
    f.finished_titles().await;
    assert_eq!(f.saved(None).await.title, None);
    assert_eq!(f.service.state().await.unwrap().error, None);

    f.mock.outcome.store(0, Ordering::Relaxed);
    f.service.call("agent.reload", json!({})).await.unwrap();
    f.wait_count(&f.mock.waiting, 2).await;
    f.mock.permits.add_permits(1);
    f.finished_titles().await;
    assert_eq!(
        f.saved(None).await.title.as_deref(),
        Some("修复首轮请求问题")
    );
    assert_eq!(f.mock.auxiliary_calls.load(Ordering::Relaxed), 2);
    assert_eq!(f.mock.main_calls.load(Ordering::Relaxed), 1);
    f.stop().await;
}

#[tokio::test]
async fn reload_keeps_an_inflight_title_on_its_original_provider_even_if_removed_from_catalog() {
    let f = Fixture::new(Some("aux/title"), false, 0).await;
    f.prompt("first user").await;
    f.wait_count(&f.mock.waiting, 1).await;
    let before = f.service.state().await.unwrap();
    let path = f.home.path().join(".config/sparrow/models.json");
    let mut models: Value = serde_json::from_slice(&tokio::fs::read(&path).await.unwrap()).unwrap();
    models["providers"]
        .as_object_mut()
        .unwrap()
        .shift_remove("aux");
    tokio::fs::write(&path, serde_json::to_vec(&models).unwrap())
        .await
        .unwrap();
    f.service.call("agent.reload", json!({})).await.unwrap();
    assert_eq!(
        f.service.state().await.unwrap().session_id,
        before.session_id
    );
    assert_eq!(f.service.shared.titles.jobs.lock().await.len(), 1);
    assert_eq!(f.mock.cancelled.load(Ordering::Relaxed), 0);
    assert_eq!(
        f.service
            .shared
            .data
            .lock()
            .await
            .as_ref()
            .unwrap()
            .config
            .auxiliary_model,
        None
    );
    f.mock.permits.add_permits(1);
    f.finished_titles().await;
    assert_eq!(
        f.saved(None).await.title.as_deref(),
        Some("修复首轮请求问题")
    );
    assert_eq!(f.mock.auxiliary_calls.load(Ordering::Relaxed), 1);
    f.stop().await;
}

#[tokio::test]
async fn shutdown_cancels_titles_for_both_active_and_inactive_sessions() {
    let f = Fixture::new(Some("aux/title"), false, 0).await;
    f.prompt("first session").await;
    f.wait_count(&f.mock.waiting, 1).await;
    let old = f.service.state().await.unwrap().session_id;
    f.service.call("session.new", json!({})).await.unwrap();
    f.prompt("second session").await;
    f.wait_count(&f.mock.waiting, 2).await;
    assert_eq!(f.service.shared.titles.jobs.lock().await.len(), 2);
    tokio::time::timeout(Duration::from_millis(500), f.service.close())
        .await
        .unwrap()
        .unwrap();
    assert!(f.service.shared.titles.jobs.lock().await.is_empty());
    f.wait_count(&f.mock.cancelled, 2).await;
    assert_eq!(f.saved(Some(&old)).await.title, None);
    assert_eq!(f.saved(None).await.title, None);
    f.stop().await;
}

#[tokio::test]
async fn failed_first_reply_still_titles_the_session_from_the_first_message() {
    let f = Fixture::new(Some("aux/title"), false, 0).await;
    f.mock.fail_main.store(true, Ordering::Relaxed);
    f.prompt("failed first user").await;
    assert!(f.service.state().await.unwrap().error.is_some());
    assert_eq!(f.mock.main_calls.load(Ordering::Relaxed), 4);
    f.wait_count(&f.mock.waiting, 1).await;
    let requests = f.mock.requests.lock().await;
    let body = &requests
        .iter()
        .find(|(_, _, body)| body["model"] == "title")
        .unwrap()
        .2;
    assert_eq!(titled_input(body), "failed first user");
    drop(requests);
    f.mock.permits.add_permits(1);
    f.finished_titles().await;
    assert_eq!(
        f.saved(None).await.title.as_deref(),
        Some("修复首轮请求问题")
    );
    // Resuming an already titled session must not generate another title.
    let id = f.service.state().await.unwrap().session_id;
    f.service.call("session.new", json!({})).await.unwrap();
    f.service
        .call("session.resume", json!({"id":id}))
        .await
        .unwrap();
    assert!(f.service.shared.titles.jobs.lock().await.is_empty());
    assert_eq!(f.mock.auxiliary_calls.load(Ordering::Relaxed), 1);
    f.stop().await;
}

#[tokio::test]
async fn title_completion_refreshes_the_tui_catalog_without_another_list_command() {
    use crate::ui::{Command, Update};
    let f = Fixture::new(Some("aux/title"), false, 0).await;
    let (commands, rx) = tokio::sync::mpsc::channel(8);
    let (updates, mut events) = tokio::sync::mpsc::channel(16);
    let worker = tokio::spawn(crate::runtime::run_worker(f.service.clone(), rx, updates));
    commands.send(Command::ListSessions).await.unwrap();
    assert!(
        matches!(events.recv().await.unwrap(), Update::Sessions(entries) if entries.is_empty())
    );
    f.prompt("first message").await;
    f.wait_count(&f.mock.waiting, 1).await;
    f.mock.permits.add_permits(1);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Update::Sessions(entries) = events.recv().await.unwrap()
                && entries
                    .iter()
                    .any(|entry| entry.title == "修复首轮请求问题")
            {
                break;
            }
        }
    })
    .await
    .unwrap();
    commands.send(Command::Exit).await.unwrap();
    worker.await.unwrap();
    f.stop().await;
}

#[tokio::test]
async fn state_titles_follow_fallbacks_and_session_switches() {
    let f = Fixture::new(None, false, 0).await;
    assert_eq!(
        f.service.state().await.unwrap().session_title,
        "New session"
    );
    f.prompt("first session fallback").await;
    let first = f.service.state().await.unwrap();
    assert_eq!(first.session_title, "first session fallback");
    assert_eq!(
        serde_json::to_value(&first).unwrap()["sessionTitle"],
        "first session fallback"
    );

    f.service.call("session.new", json!({})).await.unwrap();
    assert_eq!(
        f.service.state().await.unwrap().session_title,
        "New session"
    );
    f.prompt("second session fallback").await;
    assert_eq!(
        f.service.state().await.unwrap().session_title,
        "second session fallback"
    );
    f.service
        .call("session.resume", json!({"id":first.session_id}))
        .await
        .unwrap();
    assert_eq!(
        f.service.state().await.unwrap().session_title,
        "first session fallback"
    );
    f.stop().await;
}

#[tokio::test]
async fn disabled_auxiliary_model_does_not_send_requests() {
    for auxiliary in [None, Some("")] {
        let f = Fixture::new(auxiliary, false, 0).await;
        f.prompt("fallback title").await;
        assert!(f.service.shared.titles.jobs.lock().await.is_empty());
        assert_eq!(f.mock.auxiliary_calls.load(Ordering::Relaxed), 0);
        assert_eq!(f.saved(None).await.title(), "fallback title");
        f.stop().await;
    }
}

#[tokio::test]
async fn title_failures_do_not_fail_the_conversation_and_retry_on_resume() {
    for outcome in 1..=4 {
        let f = Fixture::new(Some("aux/title"), false, 0).await;
        f.mock.outcome.store(outcome, Ordering::Relaxed);
        f.prompt("first user").await;
        f.wait_count(&f.mock.waiting, 1).await;
        f.mock.permits.add_permits(1);
        f.finished_titles().await;
        assert_eq!(f.service.state().await.unwrap().error, None);
        assert_eq!(f.saved(None).await.title, None);
        assert_eq!(f.saved(None).await.title(), "first user");
        f.mock.outcome.store(0, Ordering::Relaxed);
        let id = f.service.state().await.unwrap().session_id;
        f.service.call("session.new", json!({})).await.unwrap();
        f.service
            .call("session.resume", json!({"id":id}))
            .await
            .unwrap();
        f.wait_count(&f.mock.waiting, 2).await;
        f.mock.permits.add_permits(1);
        f.finished_titles().await;
        assert_eq!(
            f.saved(Some(&id)).await.title.as_deref(),
            Some("修复首轮请求问题")
        );
        assert_eq!(
            f.mock.main_calls.load(Ordering::Relaxed),
            1,
            "retry must not regenerate the conversation"
        );
        f.stop().await;
    }
}

#[tokio::test]
async fn title_truncates_long_input_to_prevent_prompt_injection() {
    let f = Fixture::new(Some("aux/title"), false, 0).await;
    let long_prompt = format!("请提交当前改动：{}", "很长的详细指令".repeat(200));
    f.mock.block_main.store(true, Ordering::Relaxed);
    f.service
        .call("agent.prompt", json!({"text": long_prompt}))
        .await
        .unwrap();
    f.wait_count(&f.mock.waiting, 1).await;
    f.mock.permits.add_permits(1);
    f.finished_titles().await;

    let body = {
        let requests = f.mock.requests.lock().await;
        requests
            .iter()
            .find(|(_, _, body)| body["model"] == "title")
            .unwrap()
            .2
            .clone()
    };
    let extracted = titled_input(&body);
    assert_eq!(extracted.chars().count(), 800);

    let system_instructions = body["messages"][0]["content"][0]["text"]
        .as_str()
        .or_else(|| body["messages"][0]["content"].as_str())
        .unwrap();
    assert!(system_instructions.contains("Examples:"));
    assert!(system_instructions.contains("Commit Staged Changes"));

    f.mock.main_permits.add_permits(1);
    f.finished_turn().await;
    f.stop().await;
}
