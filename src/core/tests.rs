use super::{Response, Service};
use serde_json::{Value, json};

// Keep the small-window compaction fixtures independent of tool documentation size.
fn compaction_fixture_catalog_tokens() -> u64 {
    (serde_json::to_vec(&super::tools::definitions())
        .unwrap()
        .len() as u64)
        .div_ceil(4)
}

fn message_text(content: &Value) -> String {
    if let Some(text) = content.as_str() {
        return text.into();
    }
    content
        .as_array()
        .map(|parts| {
            parts
                .iter()
                .filter_map(|part| part["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}
#[path = "compaction_test.rs"]
mod compaction_test;
#[path = "completion_test.rs"]
mod completion_test;
#[path = "dynamic_tools_test.rs"]
mod dynamic_tools_test;
#[path = "invalid_tools_test.rs"]
mod invalid_tools_test;
#[path = "mcp_prompt_service_test.rs"]
mod mcp_prompt_service_test;
#[path = "network_retry_test.rs"]
mod network_retry_test;
#[path = "persistence_test.rs"]
mod persistence_test;
#[path = "prompts_test.rs"]
mod prompts_test;
#[path = "reload_test.rs"]
mod reload_test;
#[path = "responses_test.rs"]
mod responses_test;
#[path = "rewind_test.rs"]
mod rewind_test;
#[path = "skills_service_test.rs"]
mod skills_service_test;
#[path = "steer_test.rs"]
mod steer_test;
#[path = "tool_batch_test.rs"]
mod tool_batch_test;
#[path = "worktree_test.rs"]
mod worktree_test;
async fn state(service: &Service) -> crate::protocol::AgentState {
    service.state().await.unwrap()
}
async fn initialize(service: &Service) {
    service
        .call("agent.initialize", json!({"resume":false}))
        .await
        .unwrap();
}
async fn wait_permission(service: &Service) -> crate::protocol::PermissionRequest {
    let mut changes = service.subscribe();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if let Some(request) = state(service).await.permission_request {
                break request;
            }
            changes.changed().await.unwrap();
        }
    })
    .await
    .unwrap()
}
async fn wait_idle(service: &Service) {
    wait_idle_budget(service, std::time::Duration::from_secs(15)).await;
}
async fn wait_idle_budget(service: &Service, timeout: std::time::Duration) {
    let mut changes = service.subscribe();
    tokio::time::timeout(timeout, async {
        loop {
            if !state(service).await.busy {
                break;
            }
            changes.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn initialization_requires_explicit_models_without_installing_examples() {
    let home = tempfile::tempdir().unwrap();
    let service = Service::new(home.path().into(), home.path().into()).unwrap();
    let error = match service.call("agent.initialize", json!({})).await {
        Err(error) => error,
        Ok(_) => panic!("initialization must require model configuration"),
    };
    assert!(error.to_string().contains("complete setup"), "{error:#}");
    assert!(!home.path().join(".config/sparrow").exists());
    assert!(service.state().await.is_err());
    service.close().await.unwrap();
}

#[tokio::test]
async fn lazy_credentials_and_session_lifecycle() {
    let home = super::test_support::configured_home();
    let (_, mut models) = super::config::load(home.path()).await.unwrap();
    for provider in models
        .providers
        .values_mut()
        .filter(|provider| provider.api != "openai-codex-responses")
    {
        provider.api_key = Some("$SPARROW_DEFINITELY_MISSING_KEY_TEST".into());
    }
    tokio::fs::write(
        home.path().join(".config/sparrow/models.json"),
        serde_json::to_vec(&models).unwrap(),
    )
    .await
    .unwrap();
    let service = Service::new(home.path().into(), home.path().into()).unwrap();
    assert!(service.state().await.is_err());
    initialize(&service).await;
    assert!(service.call("agent.initialize", json!({})).await.is_err());
    let original = state(&service).await.session_id;
    let prompted_at = super::session::now();
    service
        .call("agent.prompt", json!({"text":"hello"}))
        .await
        .unwrap();
    wait_idle(&service).await;
    assert!(state(&service).await.error.is_some());
    let saved = super::session::Store::new(home.path(), home.path())
        .load(None)
        .await
        .unwrap()
        .unwrap();
    assert!(saved.last_activity_at() >= prompted_at);
    assert!(saved.messages.last().unwrap().finished_at.is_some());
    let activity = saved.last_activity_at() as f64;
    service.call("session.new", json!({})).await.unwrap();
    assert_ne!(state(&service).await.session_id, original);
    service
        .call("session.resume", json!({"id":original}))
        .await
        .unwrap();
    assert_eq!(state(&service).await.items[0].text, "hello");
    if let Response::Sessions(sessions) = service.call("session.list", json!({})).await.unwrap() {
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].updated_at, activity);
    } else {
        panic!();
    }
    service.close().await.unwrap();
}
#[tokio::test]
async fn deleting_sessions_removes_snapshots_and_replaces_the_active_one() {
    let home = super::test_support::configured_home();
    let (_, mut models) = super::config::load(home.path()).await.unwrap();
    for provider in models
        .providers
        .values_mut()
        .filter(|provider| provider.api != "openai-codex-responses")
    {
        provider.api_key = Some("$SPARROW_DEFINITELY_MISSING_KEY_TEST".into());
    }
    tokio::fs::write(
        home.path().join(".config/sparrow/models.json"),
        serde_json::to_vec(&models).unwrap(),
    )
    .await
    .unwrap();
    let service = Service::new(home.path().into(), home.path().into()).unwrap();
    initialize(&service).await;
    let store = super::session::Store::new(home.path(), home.path());
    service
        .call("agent.prompt", json!({"text":"first"}))
        .await
        .unwrap();
    wait_idle(&service).await;
    let original = state(&service).await.session_id;
    service.call("session.new", json!({})).await.unwrap();
    service
        .call("agent.prompt", json!({"text":"second"}))
        .await
        .unwrap();
    wait_idle(&service).await;
    let current = state(&service).await.session_id;

    // Deleting an inactive session leaves the active one untouched.
    if let Response::Sessions(sessions) = service
        .call("session.delete", json!({"id":original}))
        .await
        .unwrap()
    {
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, current);
    } else {
        panic!();
    }
    assert_eq!(state(&service).await.session_id, current);
    assert!(store.load(Some(&original)).await.is_err());
    assert_eq!(store.load(None).await.unwrap().unwrap().id, current);

    // Deleting the active session starts a fresh one and keeps the file gone:
    // the switch saves the old snapshot first, so the delete must outlive it.
    if let Response::Sessions(sessions) = service
        .call("session.delete", json!({"id":current}))
        .await
        .unwrap()
    {
        assert!(sessions.is_empty());
    } else {
        panic!();
    }
    assert_ne!(state(&service).await.session_id, current);
    assert!(store.load(Some(&current)).await.is_err());
    assert!(store.load(None).await.unwrap().is_none());

    // Deleting twice stays quiet; malformed IDs are rejected.
    assert!(
        service
            .call("session.delete", json!({"id":original}))
            .await
            .is_ok()
    );
    assert!(
        service
            .call("session.delete", json!({"id":"../etc"}))
            .await
            .is_err()
    );
    service.close().await.unwrap();
}

fn shell_tool() -> &'static str {
    super::tools::SHELL_TOOL
}

fn peer_command(first: &str, second: &str) -> String {
    if cfg!(windows) {
        format!(
            "Set-Content {first}.started -Value ''; for ($i = 0; $i -lt 20; $i++) {{ if (Test-Path {second}.started) {{ break }}; Start-Sleep -Milliseconds 100 }}; if (Test-Path {second}.started) {{ [System.IO.File]::WriteAllText('{first}.done', '{first}') }}"
        )
    } else {
        format!(
            "touch {first}.started; for round in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do test -f {second}.started && break; sleep 0.1; done; test -f {second}.started && printf {first} > {first}.done"
        )
    }
}

fn permission_command(first: &str) -> String {
    if cfg!(windows) {
        format!("Set-Content prompt-{first}.done -Value {first} -NoNewline")
    } else {
        format!("printf {first} > prompt-{first}.done")
    }
}

fn slow_wait_command(started_file: &str, release_file: &str, output: &str) -> String {
    if cfg!(windows) {
        format!(
            "Set-Content {started_file} -Value ''; while (-not (Test-Path {release_file})) {{ Start-Sleep -Milliseconds 10 }}; [Console]::Out.Write('{output}')"
        )
    } else {
        format!(
            "touch {started_file}; while test ! -f {release_file}; do sleep 0.01; done; printf {output}"
        )
    }
}

fn fast_output_command(output: &str) -> String {
    if cfg!(windows) {
        format!("[Console]::Out.Write('{output}')")
    } else {
        format!("printf {output}")
    }
}

fn host_barrier_first_command() -> String {
    if cfg!(windows) {
        "Set-Content host.started -Value ''; while (-not (Test-Path release-host)) { Start-Sleep -Milliseconds 10 }; [System.IO.File]::WriteAllText('from-bash.txt', 'created')".to_string()
    } else {
        "touch host.started; while test ! -f release-host; do sleep 0.01; done; printf created > from-bash.txt".to_string()
    }
}

fn host_barrier_last_command() -> String {
    if cfg!(windows) {
        "if (Test-Path from-bash.txt) { [Console]::Out.Write('last') }".to_string()
    } else {
        "test -f from-bash.txt && printf last".to_string()
    }
}

fn running_tool_checkpoint_command() -> String {
    if cfg!(windows) {
        "[System.IO.File]::WriteAllText('started.txt', 'started'); Start-Sleep -Seconds 30"
            .to_string()
    } else {
        "printf started > started.txt; sleep 30".to_string()
    }
}

/// Justification attached by mock tools that steer the fixture into an
/// explicit one-call escalation. The real tools validate that it is nonempty.
const FIXTURE_JUSTIFICATION: &str = "fixture requests one-call escalation";

/// Legacy fixture steering: the old permission object no longer reaches config.
/// A surface whose rule was `ask` instead makes the mock tool call request
/// explicit Full Access, preserving approval-wait coverage.
fn fixture_surface_asks(rule: &Value) -> bool {
    match rule {
        Value::String(action) => action == "ask",
        Value::Object(entries) => entries.values().any(fixture_surface_asks),
        _ => false,
    }
}

fn fixture_escalates(steering: &Value, tool: &str) -> bool {
    if !matches!(tool, "write" | "edit" | "bash" | "pwsh") {
        return false;
    }
    steering
        .get(tool)
        .or_else(|| steering.get("*"))
        .is_some_and(fixture_surface_asks)
}

fn escalate_fixture_tool_calls(data: &mut Value, steering: &Value) {
    let Some(calls) = data["choices"][0]["delta"]["tool_calls"].as_array_mut() else {
        return;
    };
    for call in calls {
        let tool = call["function"]["name"].as_str().unwrap_or_default();
        if !fixture_escalates(steering, tool) {
            continue;
        }
        let Ok(mut args) =
            serde_json::from_str::<Value>(call["function"]["arguments"].as_str().unwrap_or("{}"))
        else {
            continue;
        };
        let Some(object) = args.as_object_mut() else {
            continue;
        };
        object.insert("sandbox_permissions".into(), json!("danger-full-access"));
        object.insert("justification".into(), json!(FIXTURE_JUSTIFICATION));
        call["function"]["arguments"] = json!(args.to_string());
    }
}

struct MockState {
    count: std::sync::atomic::AtomicUsize,
    request_events: tokio::sync::watch::Sender<usize>,
    branch_responses: tokio::sync::Semaphore,
    requests: tokio::sync::Mutex<Vec<Value>>,
    mode: &'static str,
    /// Test-only steering; never serialized into production config.
    steering: Value,
}
async fn mock(
    axum::extract::State(state): axum::extract::State<std::sync::Arc<MockState>>,
    axum::Json(body): axum::Json<Value>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let summary = body.get("tools").is_none();
    let branch_request = summary
        && message_text(&body["messages"][0]["content"]).starts_with("Generate a git branch name");
    let summary_max_tokens = body["max_tokens"].as_u64().unwrap_or(0);
    let mode = state.mode.strip_prefix("json-").unwrap_or(state.mode);
    let summary_output_limited = summary_max_tokens
        < if mode == "summary-context-budget" {
            4096
        } else {
            2048
        };
    let folded_summary = if matches!(mode, "summary-fold" | "summary-fold-fail-last") {
        let transcript = body["messages"].to_string();
        let summary = ["EARLY_REQUIREMENT", "MIDDLE_DECISION", "CURRENT_TASK"]
            .into_iter()
            .filter(|marker| transcript.contains(marker))
            .collect::<Vec<_>>()
            .join(" ");
        if summary.is_empty() {
            "summary".into()
        } else {
            summary
        }
    } else {
        String::new()
    };
    // Long-loop tests only need the count; do not retain hundreds of full transcripts.
    if !matches!(state.mode, "many-tools" | "endless-tools") {
        state.requests.lock().await.push(body);
    }
    let count = state
        .count
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    state
        .request_events
        .send_modify(|received| *received = (*received).max(count + 1));
    // Hold only branch-name responses, not the title requests after a switch.
    // Each permit releases one response, even if granted before the handler waits.
    if branch_request
        && (state.mode == "worktree-gated" || (state.mode == "worktree-retry-cancel" && count == 1))
    {
        state.branch_responses.acquire().await.unwrap().forget();
    }
    if summary
        && ((state.mode == "summary-context-limit" && count == 0)
            || state.mode == "summary-context-limit-always")
    {
        return (axum::http::StatusCode::BAD_REQUEST, axum::Json(json!({"error":{"code":"context_length_exceeded", "message":"mock input overflow"}}))).into_response();
    }
    if summary && state.mode == "worktree-rate-limit" {
        return (
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            axum::Json(json!({"error":{"code":"rate_limit_exceeded","message":"original branch rate limit"}})),
        ).into_response();
    }
    if summary
        && (state.mode == "worktree-http-error"
            || (state.mode == "worktree-transport-transient" && count == 0)
            || (state.mode == "worktree-invalid-then-transport" && count == 1)
            || (state.mode == "summary-error-after-checkpoint" && count == 2))
    {
        return (
            axum::http::StatusCode::UNAUTHORIZED,
            axum::Json(json!({"error":{"message":"invalid credentials"}})),
        )
            .into_response();
    }
    if summary && state.mode == "worktree-stalled-stream" {
        use futures_util::StreamExt;
        let first = futures_util::stream::once(async {
            Ok::<_, std::convert::Infallible>(
                "data: {\"choices\":[{\"delta\":{\"content\":\"modify-title-style\"}}]}\n\n"
                    .to_owned(),
            )
        });
        let body = axum::body::Body::from_stream(first.chain(futures_util::stream::pending()));
        return axum::response::Response::builder()
            .header("content-type", "text/event-stream")
            .body(body)
            .unwrap();
    }
    if !summary && mode == "retry-timeout-success" && count < 2 {
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
    }
    if !summary && mode == "retry-http-error" {
        return (axum::http::StatusCode::UNAUTHORIZED, "private-server-error").into_response();
    }
    let provider_failure = match mode {
        "rate-limit-once" => count == 0,
        "retry-http-error-success" | "retry-provider-error-success" => count < 2,
        "retry-provider-error-exhausted" | "retry-provider-error-invalid-key" => count < 4,
        _ => false,
    };
    if !summary && provider_failure {
        if mode == "rate-limit-once" {
            return (
                axum::http::StatusCode::TOO_MANY_REQUESTS,
                "  {\"error\": {\"code\": \"context_length_exceeded\", \"message\": \"private-upstream-error apiKey=test-key prompt=原始请求\"}}\n",
            ).into_response();
        }
        if mode == "retry-http-error-success" {
            return (
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                "  {\"error\": {\"code\": \"server_error\", \"message\": \"private-upstream-error apiKey=test-key prompt=原始请求\"}}\n",
            ).into_response();
        }
        let code = if mode == "retry-provider-error-invalid-key" {
            "invalid_api_key"
        } else {
            "server_error"
        };
        return (
            [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
            format!("data: {{\"error\":{{\"code\":\"{code}\",\"message\":\"private-upstream-error apiKey=test-key prompt=原始请求\"}}}}\n\n"),
        ).into_response();
    }
    if !summary && mode == "retry-eof-success" && count < 2 {
        return (
            [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
            "data: {\"choices\":[{\"delta\":{\"content\":\"discarded answer\"}}]}\n\n",
        )
            .into_response();
    }
    if !summary && mode == "retry-open" && count > 0 {
        return axum::response::Response::builder()
            .header("content-type", "text/event-stream")
            .body(axum::body::Body::from_stream(
                futures_util::stream::pending::<Result<&str, std::io::Error>>(),
            ))
            .unwrap();
    }
    if !summary && (state.mode == "invalid-stream-json" || (mode == "retry-invalid" && count > 0)) {
        return (
            [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
            "data: {private-prompt\n\n",
        )
            .into_response();
    }
    if !summary && mode == "retry-reasoning-stream" && count == 1 {
        use futures_util::StreamExt;
        let first = futures_util::stream::once(async move {
            let payload = json!({"choices":[{"delta":{"reasoning_content":"thinking about it"}}]});
            Ok::<_, std::io::Error>(format!("data: {payload}\n\n"))
        });
        let second = futures_util::stream::once(async {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            let payload = json!({"choices":[{"delta":{"content":"done"},"finish_reason":"stop"}],"usage":{"prompt_tokens":30,"completion_tokens":10,"total_tokens":40}});
            Ok::<_, std::io::Error>(format!("data: {payload}\n\ndata: [DONE]\n\n"))
        });
        return axum::response::Response::builder()
            .header("content-type", "text/event-stream")
            .body(axum::body::Body::from_stream(first.chain(second)))
            .unwrap();
    }
    if (!summary
        && (state.mode == "truncated-stream"
            || (mode == "retry-success" && count < 2)
            || (mode == "retry-third-success" && count < 3)
            || (matches!(
                mode,
                "retry-open" | "retry-invalid" | "retry-reasoning-stream"
            ) && count == 0)
            || (mode == "tool-retry-success" && matches!(count, 1 | 2))))
        || (summary && mode == "summary-retry-success" && count < 3)
    {
        use futures_util::StreamExt;
        let json_body = state.mode.starts_with("json-");
        let first = futures_util::stream::once(async move {
            let payload = if summary {
                json!({"choices":[{"delta":{"content":"discarded summary"}}]})
            } else {
                json!({"choices":[{"delta":{"content":"partial answer","reasoning_content":"discarded reasoning","tool_calls":[{"index":0,"id":"discarded-call","function":{"name":"write","arguments":"{\"path\":\"should-not-run.txt\",\"content\":\"bad\"}"}}]}}],"usage":{"prompt_tokens":500,"completion_tokens":499,"total_tokens":999}})
            };
            Ok::<_, std::io::Error>(if json_body {
                "{\"choices\":[".into()
            } else {
                format!("data: {payload}\n\n")
            })
        });
        let tail = futures_util::stream::once(async {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            Err::<String, _>(std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "mock reset",
            ))
        });
        return axum::response::Response::builder()
            .header(
                "content-type",
                if json_body {
                    "application/json"
                } else {
                    "text/event-stream"
                },
            )
            .body(axum::body::Body::from_stream(first.chain(tail)))
            .unwrap();
    }
    let mut data = if (matches!(
        mode,
        "tool"
            | "tool-retry-success"
            | "mcp-connect"
            | "tool-length"
            | "tool-filtered"
            | "tool-missing-finish"
            | "tool-invalid-finish"
            | "tool-checkpoint"
            | "tool-error-checkpoint"
            | "running-tool-checkpoint"
            | "parallel-tools"
            | "parallel-permission"
    ) && count == 0)
        || (mode.starts_with("batch-") && count == 0)
        || (state.mode == "repeated-tool" && count % 2 == 0)
        || (state.mode == "tool-after-compaction" && count == 2 && !summary)
        || (state.mode == "many-tools" && count < 260)
        || state.mode == "endless-tools"
        || (state.mode == "worktree-tool" && !summary && count == 1)
        || (state.mode == "worktree-permission" && !summary && matches!(count, 0 | 3))
    {
        json!({"choices":[{"delta":{"reasoning_content":"checking","tool_calls":[{"index":0,"id":"test-call","function":{"name":"write","arguments":"{\"path\":\"created.txt\",\"content\":\"hello\"}"}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":20,"completion_tokens":5,"total_tokens":25}})
    } else if summary && state.mode == "summary-error" && count >= 4 {
        // A split compaction issues a history summary and then a turn-prefix
        // summary; fail the second compaction's first summary call.
        json!({"error":{"message":"mock summary failure"}})
    } else if !summary
        && ((state.mode == "error-after-compaction" && (2..=5).contains(&count))
            || state.mode == "worktree-main-error")
    {
        json!({"error":{"message":"mock ordinary request failure"}})
    } else if state.mode == "slow"
        || (state.mode == "steer-slow-first" && count == 0)
        || (summary && state.mode == "slow-summary")
        || (summary && state.mode == "summary-budget-slow" && !summary_output_limited)
        || (state.mode == "compaction-slow-next" && count >= 2 && !summary)
        || (matches!(mode, "tool-checkpoint" | "tool-error-checkpoint") && count >= 1)
    {
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        json!({})
    } else {
        json!({"choices":[{"delta":{"content":if summary && state.mode == "empty-summary" { "" } else if summary { "summary" } else { "done" }},"finish_reason":"stop"}],"usage":{"prompt_tokens":30,"completion_tokens":10,"total_tokens":40}})
    };
    if summary && state.mode.starts_with("worktree") {
        let delay = match (state.mode, count) {
            ("worktree-retry-floor", 0) => 700,
            ("worktree-retry-floor", 1) => 700,
            ("worktree-retry-budget", _) => 1500,
            _ => 0,
        };
        tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
        let empty = state.mode == "worktree-empty"
            || (matches!(
                state.mode,
                "worktree-empty-retry" | "worktree-rejection-update"
            ) && count == 0);
        let invalid = match state.mode {
            "worktree-invalid" => true,
            "worktree-retry-floor" | "worktree-retry-budget" | "worktree-retry-cancel" => {
                count == 0
            }
            // The guided retry after a rejected name succeeds.
            "worktree-retry" | "worktree-invalid-then-transport" => count == 0,
            "worktree-retry-fifth" => count < 5,
            "worktree-rejection-update" => count < 2,
            // All 6 attempts (initial + 5 retries) are rejected; the next attempt succeeds.
            "worktree-fail-then-create" => count < 6,
            "worktree-fail-twice-then-create" => count < 12,
            _ => false,
        };
        data["choices"][0]["delta"]["content"] = json!(if empty {
            " \n\t"
        } else if state.mode == "worktree-rejection-update" && count == 1 {
            "Second invalid explanation without branch"
        } else if invalid {
            "Here is a branch name that describes your requirement"
        } else {
            "  \"Modify_Title@@Style\"  "
        });
    }
    if state.mode == "mcp-connect" && count == 0 {
        data["choices"][0]["delta"]["tool_calls"][0]["function"] =
            json!({"name":"mcp","arguments":"{\"connect\":\"slow\"}"});
    }
    if mode == "parallel-tools" && count == 0 {
        // Each command only exits successfully once the other call has started.
        // Written without `[`, substitutions or shell wrappers so the permission
        // analyzer still classifies the batch as direct commands.
        let shell = shell_tool();
        data["choices"][0]["delta"]["tool_calls"] = json!([
            {"index":0,"id":"call-a","function":{"name":shell,"arguments":json!({"command":peer_command("a","b")}).to_string()}},
            {"index":1,"id":"call-b","function":{"name":shell,"arguments":json!({"command":peer_command("b","a")}).to_string()}}
        ]);
    }
    if mode == "parallel-permission" && count == 0 {
        let shell = shell_tool();
        data["choices"][0]["delta"]["tool_calls"] = json!([
            {"index":0,"id":"call-a","function":{"name":shell,"arguments":json!({"command":permission_command("a")}).to_string()}},
            {"index":1,"id":"call-b","function":{"name":shell,"arguments":json!({"command":permission_command("b")}).to_string()}}
        ]);
    }
    if mode.starts_with("batch-") && count == 0 {
        let call = |index: usize, id: &str, name: &str, args: Value| json!({"index":index,"id":id,"function":{"name":name,"arguments":args.to_string()}});
        data["choices"][0]["delta"]["tool_calls"] = match mode {
            "batch-duplicate-id" | "batch-empty-id" => {
                let id = if mode == "batch-empty-id" {
                    ""
                } else {
                    "duplicate"
                };
                json!([
                    call(0, id, "write", json!({"path":"first.txt","content":"a"})),
                    call(1, id, "write", json!({"path":"second.txt","content":"b"}))
                ])
            }
            "batch-file-order" => json!([
                call(
                    0,
                    "write-first",
                    "write",
                    json!({"path":"shared.txt","content":"one"})
                ),
                call(
                    1,
                    "edit-second",
                    "edit",
                    json!({"path":if cfg!(windows) { "SHARED.txt" } else { "alias/shared.txt" },"edits":[{"oldText":"one","newText":"two"}]})
                ),
                call(2, "read-third", "read", json!({"path":"./shared.txt"})),
                call(
                    3,
                    "write-last",
                    "write",
                    json!({"path":"shared.txt","content":"last"})
                )
            ]),
            "batch-out-of-order" => json!([
                call(
                    0,
                    "slow",
                    shell_tool(),
                    json!({"command":slow_wait_command("a.started", "release-a", "slow-result")})
                ),
                call(
                    1,
                    "fast",
                    shell_tool(),
                    json!({"command":fast_output_command("fast-result")})
                )
            ]),
            "batch-many" => Value::Array(
                (0..10)
                    .map(|index| {
                        call(
                            index,
                            &format!("job-{index}"),
                            shell_tool(),
                            json!({"command":slow_wait_command(
                                &format!("job-{index}.started"),
                                &format!("release-{index}"),
                                &format!("result-{index}"),
                            )}),
                        )
                    })
                    .collect(),
            ),
            "batch-stale-target" => json!([
                call(
                    0,
                    "file",
                    "write",
                    json!({"path":"link/new.txt","content":"must not escape"})
                ),
                call(
                    1,
                    "permission",
                    shell_tool(),
                    json!({"command":permission_command("done")})
                )
            ]),
            "batch-file-queue" => json!([call(
                0,
                "file",
                "write",
                json!({"path":"link/new.txt","content":"must not escape"})
            )]),
            "batch-independent-files" => json!([
                call(0, "blocked-read", "read", json!({"path":"left.txt"})),
                call(
                    1,
                    "independent-write",
                    "write",
                    json!({"path":"right.txt","content":"right"})
                ),
                call(
                    2,
                    "ordered-edit",
                    "edit",
                    json!({"path":"right.txt","edits":[{"oldText":"right","newText":"done"}]})
                )
            ]),
            "batch-host-barrier" => json!([
                call(
                    0,
                    "host-first",
                    shell_tool(),
                    json!({"command":host_barrier_first_command()})
                ),
                call(1, "file-second", "read", json!({"path":"from-bash.txt"})),
                call(
                    2,
                    "host-last",
                    shell_tool(),
                    json!({"command":host_barrier_last_command()})
                )
            ]),
            "batch-mixed-errors" => json!([
                call(
                    0,
                    "invalid",
                    "write",
                    json!({"path":"","content":"invalid"})
                ),
                call(
                    1,
                    "valid",
                    "write",
                    json!({"path":"valid.txt","content":"valid"})
                )
            ]),
            _ => panic!("Unknown batch test mode"),
        };
    }
    if mode == "running-tool-checkpoint" && count == 0 {
        data["choices"][0]["delta"]["tool_calls"][0]["function"] = json!({
            "name":shell_tool(),
            "arguments":json!({"command":running_tool_checkpoint_command()}).to_string()
        });
    }
    if mode == "tool-error-checkpoint" && count == 0 {
        data["choices"][0]["delta"]["tool_calls"][0]["function"] = json!({
            "name":"read","arguments":"{\"path\":\"missing.txt\"}"
        });
    }
    let invalid_escalation = if count == 0 {
        match mode {
            "invalid-escalation-read" => Some((
                "read",
                json!({"path":"source.txt","sandbox_permissions":"danger-full-access","justification":"reads must not escalate"}),
            )),
            "invalid-escalation-justification" => Some((
                "write",
                json!({"path":"created.txt","content":"hello","sandbox_permissions":"danger-full-access"}),
            )),
            "invalid-escalation-empty" => Some((
                "write",
                json!({"path":"created.txt","content":"hello","sandbox_permissions":"danger-full-access","justification":"   "}),
            )),
            _ => None,
        }
    } else {
        None
    };
    if let Some((name, arguments)) = invalid_escalation {
        data["choices"][0]["delta"]["tool_calls"] = json!([
            {"index":0,"id":"invalid-escalation","function":{"name":name,"arguments":arguments.to_string()}}
        ]);
        data["choices"][0]["finish_reason"] = json!("tool_calls");
    }
    if !summary {
        escalate_fixture_tool_calls(&mut data, &state.steering);
        match mode {
            "tool-length" | "text-length" => data["choices"][0]["finish_reason"] = json!("length"),
            "tool-filtered" | "text-filtered" => {
                data["choices"][0]["finish_reason"] = json!("content_filter");
            }
            "tool-missing-finish" | "text-missing-finish" => {
                data["choices"][0]["finish_reason"] = Value::Null;
            }
            "tool-invalid-finish" | "text-invalid-finish" => {
                data["choices"][0]["finish_reason"] = json!("unexpected");
            }
            _ => {}
        }
    }
    if matches!(state.mode, "compaction" | "compaction-slow-next") && count == 0 && !summary {
        // Automatic compaction now trusts server usage. Give the first turn a
        // realistic near-limit sample instead of relying on its JSON byte size
        // to override the mock's otherwise tiny 40-token total.
        let prompt_tokens = 9000 + compaction_fixture_catalog_tokens();
        data["usage"] = json!({"prompt_tokens":prompt_tokens,"completion_tokens":10,"total_tokens":prompt_tokens + 10});
    }
    if state.mode == "missing-usage-after-compaction" && count == 2 && !summary {
        data.as_object_mut().unwrap().remove("usage");
    }
    if summary {
        match state.mode.strip_prefix("json-").unwrap_or(state.mode) {
            // Reproduce a summary that needs more than the initial output budget.
            "summary-budget-limit" | "summary-budget-slow" | "summary-context-budget"
                if summary_output_limited =>
            {
                data["choices"][0]["delta"] = json!({"reasoning_content":"still thinking",
                    "content":"incomplete checkpoint"});
                data["choices"][0]["finish_reason"] = json!("length");
            }
            "summary-respects-budget" if summary_max_tokens < 10 => {
                data["choices"][0]["delta"] = json!({"content":"incomplete"});
                data["choices"][0]["finish_reason"] = json!("length");
                data["usage"]["completion_tokens"] = json!(summary_max_tokens);
                data["usage"]["total_tokens"] = json!(30 + summary_max_tokens);
            }
            "summary-fold" | "summary-fold-fail-last" => {
                if mode == "summary-fold-fail-last" && folded_summary.contains("CURRENT_TASK") {
                    data["choices"][0]["delta"] = json!({"content": "incomplete checkpoint"});
                    data["choices"][0]["finish_reason"] = json!("length");
                } else {
                    data["choices"][0]["delta"] = json!({"content": folded_summary});
                }
            }
            "summary-length" => data["choices"][0]["finish_reason"] = json!("length"),
            "summary-filtered" => data["choices"][0]["finish_reason"] = json!("content_filter"),
            "summary-tool" => {
                data["choices"][0]["delta"]["tool_calls"] = json!([{"index":0,"id":"summary-call","function":{"name":"write","arguments":"{\"path\":\"should-not-exist\",\"content\":\"bad\"}"}}]);
                data["choices"][0]["finish_reason"] = json!("tool_calls");
            }
            "summary-legacy-tool" => {
                data["choices"][0]["delta"]["function_call"] =
                    json!({"name":"write","arguments":"{}"});
            }
            "summary-missing-finish" => data["choices"][0]["finish_reason"] = Value::Null,
            _ => {}
        }
    }
    if state.mode.starts_with("json-") {
        let delta = data["choices"][0]
            .as_object_mut()
            .unwrap()
            .remove("delta")
            .unwrap();
        data["choices"][0]["message"] = delta;
        return axum::Json(data).into_response();
    }
    (
        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
        format!("data: {data}\n\ndata: [DONE]\n\n"),
    )
        .into_response()
}

/// `steering` preserves the old fixture vocabulary: `ask` surfaces make the
/// mock tool call request explicit escalation. It is never written to config.
async fn fixture(
    mode: &'static str,
    steering: Value,
) -> (
    tempfile::TempDir,
    Service,
    std::sync::Arc<MockState>,
    tokio::task::JoinHandle<()>,
) {
    fixture_with_permission_timeout(mode, steering, 180_000).await
}

async fn fixture_with_permission_timeout(
    mode: &'static str,
    steering: Value,
    timeout_ms: u64,
) -> (
    tempfile::TempDir,
    Service,
    std::sync::Arc<MockState>,
    tokio::task::JoinHandle<()>,
) {
    let home = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let mock_state = std::sync::Arc::new(MockState {
        count: std::sync::atomic::AtomicUsize::new(0),
        request_events: tokio::sync::watch::channel(0).0,
        branch_responses: tokio::sync::Semaphore::new(0),
        requests: tokio::sync::Mutex::new(vec![]),
        mode,
        steering,
    });
    let app = axum::Router::new()
        .route("/v1/chat/completions", axum::routing::post(mock))
        .with_state(mock_state.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    tokio::fs::create_dir_all(home.path().join(".config/sparrow"))
        .await
        .unwrap();
    tokio::fs::write(home.path().join(".config/sparrow/config.json"),serde_json::to_vec(&json!({"defaultModel":"test/model/off","permissionTimeoutMs":timeout_ms,"compaction":{"reserveTokens":1024,"keepRecentTokens":512,"summaryMaxTokens":819}})).unwrap()).await.unwrap();
    tokio::fs::write(home.path().join(".config/sparrow/models.json"),serde_json::to_vec(&json!({"providers":{"test":{"api":"openai-completions","baseUrl":url,"models":[{"id":"model","name":"Mock","reasoning":true,"contextWindow":if matches!(mode, "compaction" | "compaction-slow-next") { 15000 + compaction_fixture_catalog_tokens() } else { 100000 },"maxTokens":4096}]}}})).unwrap()).await.unwrap();
    let service = Service::new(home.path().into(), home.path().into()).unwrap();
    initialize(&service).await;
    (home, service, mock_state, server)
}
#[tokio::test]
async fn generation_failures_expose_causes_without_polluting_session_messages() {
    for mode in ["invalid-stream-json", "truncated-stream"] {
        let (home, service, _, server) = fixture(mode, json!({"*":"allow"})).await;
        service
            .call("agent.prompt", json!({"text":"hello"}))
            .await
            .unwrap();
        wait_idle(&service).await;
        let state = state(&service).await;
        let error = state.error.as_deref().unwrap();
        if mode == "invalid-stream-json" {
            assert!(
                error.starts_with("Rig model request failed (json,"),
                "{error}"
            );
        } else {
            assert!(error.contains("Rig model request failed (http,"), "{error}");
            assert!(state.items.iter().any(|item| item.text == "partial answer"));
        }
        assert!(!error.contains("private-prompt"), "{error}");
        let saved = super::session::Store::new(home.path(), home.path())
            .load(None)
            .await
            .unwrap()
            .unwrap();
        let messages = serde_json::to_string(&saved.messages).unwrap();
        assert!(!messages.contains(error));
        assert!(!messages.contains("private-prompt"));
        service.close().await.unwrap();
        server.abort();
        let _ = server.await;
    }
}

#[tokio::test]
async fn streamed_tool_loop_usage_and_saved_recovery() {
    let (home, service, mock, server) = fixture("tool", json!({"*":"allow"})).await;
    service
        .call("agent.prompt", json!({"text":"create file"}))
        .await
        .unwrap();
    wait_idle(&service).await;
    let state = state(&service).await;
    assert_eq!(state.error, None);
    assert_eq!(state.context_tokens, Some(40));
    assert_eq!(
        tokio::fs::read_to_string(home.path().join("created.txt"))
            .await
            .unwrap(),
        "hello"
    );
    assert!(
        state
            .items
            .iter()
            .any(|i| i.tool_name.as_deref() == Some("write")
                && i.status.as_deref() == Some("success"))
    );
    let requests = mock.requests.lock().await;
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"] == "tool")
    );
    drop(requests);
    service.close().await.unwrap();
    let restored = Service::new(home.path().into(), home.path().into()).unwrap();
    restored
        .call("agent.initialize", json!({"resume":true}))
        .await
        .unwrap();
    assert_eq!(restored.state().await.unwrap().items, state.items);
    restored.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn streamed_thinking_records_when_thinking_returned() {
    let (home, service, _, server) = fixture("tool", json!({"*":"allow"})).await;
    service
        .call("agent.prompt", json!({"text":"create file"}))
        .await
        .unwrap();
    wait_idle(&service).await;
    let snapshot = state(&service).await;
    let store = super::session::Store::new(home.path(), home.path());
    let saved = store
        .load(Some(&snapshot.session_id))
        .await
        .unwrap()
        .unwrap();
    let thought = saved
        .messages
        .iter()
        .find(|message| !message.reasoning.is_empty())
        .unwrap();
    let started = thought
        .reasoning_started_at
        .expect("streamed thinking records when it returned");
    assert!(started >= thought.started_at);
    assert!(thought.reasoning_finished_at.unwrap() >= started);
    let thinking = snapshot
        .items
        .iter()
        .find(|item| item.kind == crate::protocol::ItemKind::Thinking)
        .unwrap();
    assert_eq!(
        thinking.started_at,
        Some(started),
        "the thinking timer runs from the first thinking content, not the request"
    );
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}
#[tokio::test]
async fn permissions_wait_deny_and_cancel() {
    let (home, service, _, server) = fixture("tool", json!({"*":"ask"})).await;
    service
        .call("agent.prompt", json!({"text":"create file"}))
        .await
        .unwrap();
    let mut changes = service.subscribe();
    let pending = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let state = state(&service).await;
            if let Some(request) = state.permission_request {
                break request;
            }
            changes.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert!(!home.path().join("created.txt").exists());
    assert_eq!(pending.tool, "write");
    assert!(pending.input.contains("created.txt"), "{}", pending.input);
    assert_eq!(
        pending.justification.as_deref(),
        Some(FIXTURE_JUSTIFICATION)
    );
    assert!(
        service
            .call(
                "permission.respond",
                json!({"id":"wrong","decision":"allow_once"})
            )
            .await
            .is_err()
    );
    service
        .call(
            "permission.respond",
            json!({"id":pending.id,"decision":"deny","reason":"do not modify"}),
        )
        .await
        .unwrap();
    wait_idle(&service).await;
    assert!(!home.path().join("created.txt").exists());
    assert!(state(&service).await.items.iter().any(|i| {
        i.output
            .as_deref()
            .is_some_and(|t| t.contains("do not modify"))
    }));
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn explicit_escalation_is_limited_to_effectful_tools_and_requires_justification() {
    for (mode, expected) in [
        ("invalid-escalation-read", "sandbox_permissions"),
        ("invalid-escalation-justification", "justification"),
        ("invalid-escalation-empty", "justification"),
    ] {
        let (home, service, _, server) = fixture(mode, json!({"*":"allow"})).await;
        tokio::fs::write(home.path().join("source.txt"), "private")
            .await
            .unwrap();
        service
            .call("agent.prompt", json!({"text":"run invalid escalation"}))
            .await
            .unwrap();
        wait_idle(&service).await;
        let snapshot = state(&service).await;
        assert_eq!(snapshot.error, None, "{mode}");
        assert!(snapshot.permission_request.is_none(), "{mode}");
        let tool = snapshot
            .items
            .iter()
            .find(|item| item.tool_name.is_some())
            .unwrap();
        assert_eq!(tool.status.as_deref(), Some("error"), "{mode}");
        assert!(
            tool.output
                .as_deref()
                .unwrap_or_default()
                .contains(expected),
            "{mode}: {}",
            tool.output.as_deref().unwrap_or_default()
        );
        assert!(!home.path().join("created.txt").exists(), "{mode}");
        service.close().await.unwrap();
        server.abort();
        let _ = server.await;
    }
}

#[tokio::test]
async fn unanswered_permissions_time_out_and_continue_without_executing_the_tool() {
    let (home, service, mock, server) =
        fixture_with_permission_timeout("repeated-tool", json!({"*":"ask"}), 150).await;
    for prompt in ["first", "second"] {
        service
            .call("agent.prompt", json!({"text":prompt}))
            .await
            .unwrap();
        let pending = wait_permission(&service).await;
        assert!(state(&service).await.busy);
        wait_idle(&service).await;
        let snapshot = state(&service).await;
        assert_eq!(snapshot.error, None);
        assert!(snapshot.permission_request.is_none());
        assert_eq!(
            snapshot
                .items
                .iter()
                .rev()
                .find(|item| item.kind == crate::protocol::ItemKind::Assistant)
                .unwrap()
                .text,
            "done"
        );
        assert_eq!(
            snapshot.items.last().unwrap().status.as_deref(),
            Some("worked")
        );
        assert!(
            snapshot
                .items
                .iter()
                .any(|item| item.output.as_deref().is_some_and(|output| {
                    output.contains("timed out after 150 ms")
                        && output.contains("automatically denied")
                }))
        );
        assert!(!home.path().join("created.txt").exists());
        assert!(
            service
                .call(
                    "permission.respond",
                    json!({"id":pending.id,"decision":"allow_session"})
                )
                .await
                .is_err()
        );
    }
    assert_eq!(mock.count.load(std::sync::atomic::Ordering::Relaxed), 4);
    let requests = mock.requests.lock().await;
    assert!(
        requests[1]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| {
                message["role"] == "tool"
                    && message["content"]
                        .as_str()
                        .is_some_and(|text| text.contains("automatically denied"))
            })
    );
    drop(requests);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn permission_reply_before_deadline_wins_and_cancellation_does_not_wait_for_timeout() {
    let (home, service, _, server) =
        fixture_with_permission_timeout("repeated-tool", json!({"*":"ask"}), 1000).await;
    service
        .call("agent.prompt", json!({"text":"approve"}))
        .await
        .unwrap();
    let pending = wait_permission(&service).await;
    service
        .call(
            "permission.respond",
            json!({"id":pending.id,"decision":"allow_once"}),
        )
        .await
        .unwrap();
    wait_idle(&service).await;
    assert_eq!(state(&service).await.error, None);
    assert!(home.path().join("created.txt").exists());
    service
        .call("agent.prompt", json!({"text":"cancel"}))
        .await
        .unwrap();
    let pending = wait_permission(&service).await;
    tokio::time::timeout(
        std::time::Duration::from_millis(300),
        service.call("agent.cancel", json!({})),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!state(&service).await.busy);
    assert!(state(&service).await.permission_request.is_none());
    assert!(
        service
            .call(
                "permission.respond",
                json!({"id":pending.id,"decision":"allow_once"})
            )
            .await
            .is_err()
    );
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn session_approval_enables_full_access_and_fixes_turn_selection() {
    let (home, service, mock, server) = fixture("repeated-tool", json!({"*":"ask"})).await;
    service
        .call("agent.prompt", json!({"text":"create"}))
        .await
        .unwrap();
    let pending = wait_permission(&service).await;
    assert_eq!(pending.tool, "write");
    assert_eq!(
        pending.justification.as_deref(),
        Some(FIXTURE_JUSTIFICATION)
    );
    service.call("thinking.cycle", json!({})).await.unwrap();
    service
        .call(
            "permission.respond",
            json!({"id":pending.id,"decision":"allow_session"}),
        )
        .await
        .unwrap();
    wait_idle(&service).await;
    assert!(state(&service).await.full_access);
    let requests = mock.requests.lock().await;
    assert_eq!(requests[0]["reasoning_effort"], "none");
    assert_eq!(requests[1]["reasoning_effort"], "none");
    drop(requests);
    service
        .call("agent.prompt", json!({"text":"again"}))
        .await
        .unwrap();
    // Full Access survives the next turn, so the repeated escalated write runs
    // without another prompt.
    wait_idle(&service).await;
    let snapshot = state(&service).await;
    assert!(snapshot.permission_request.is_none());
    assert!(snapshot.full_access);
    assert_eq!(mock.requests.lock().await[2]["reasoning_effort"], "minimal");
    assert_eq!(
        tokio::fs::read_to_string(home.path().join("created.txt"))
            .await
            .unwrap(),
        "hello"
    );
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn toggling_full_access_approves_a_pending_escalation_and_new_sessions_reset_it() {
    let (home, service, _, server) = fixture("tool", json!({"*":"ask"})).await;
    service
        .call("agent.prompt", json!({"text":"create"}))
        .await
        .unwrap();
    let _ = wait_permission(&service).await;
    service
        .call("sandbox.toggleFullAccess", json!({}))
        .await
        .unwrap();
    wait_idle(&service).await;
    let snapshot = state(&service).await;
    assert!(snapshot.full_access);
    assert!(snapshot.permission_request.is_none());
    assert_eq!(snapshot.error, None);
    assert_eq!(
        tokio::fs::read_to_string(home.path().join("created.txt"))
            .await
            .unwrap(),
        "hello"
    );
    service.call("session.new", json!({})).await.unwrap();
    assert!(!state(&service).await.full_access);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn cancellation_unblocks_permission_waits() {
    let (home, service, _, server) = fixture("tool", json!({"*":"ask"})).await;
    service
        .call("agent.prompt", json!({"text":"create"}))
        .await
        .unwrap();
    let _ = wait_permission(&service).await;
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        service.call("agent.cancel", json!({})),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!state(&service).await.busy);
    assert!(state(&service).await.permission_request.is_none());
    assert!(!home.path().join("created.txt").exists());
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}
#[cfg(unix)]
#[tokio::test]
async fn service_cancel_and_shutdown_do_not_wait_for_mcp_connect_timeout() {
    for shutdown in [false, true] {
        let (home, service, _, server) = fixture("mcp-connect", json!({"*":"allow"})).await;
        tokio::fs::write(
            home.path().join(".config/sparrow/mcp.json"),
            serde_json::to_vec(&json!({"mcpServers":{"slow":{"command":"bash","args":["-c","printf '%s' \"$$\" > child.pid; while IFS= read -r request; do :; done"]}},"settings":{"timeoutMs":60000}})).unwrap(),
        ).await.unwrap();
        service.call("agent.reload", json!({})).await.unwrap();
        service
            .call("agent.prompt", json!({"text":"connect"}))
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while !home.path().join("child.pid").exists() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let pid: i32 = tokio::fs::read_to_string(home.path().join("child.pid"))
            .await
            .unwrap()
            .parse()
            .unwrap();
        let result = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            if shutdown {
                service.close().await
            } else {
                service.call("agent.cancel", json!({})).await.map(|_| ())
            }
        })
        .await;
        // Also close after cancellation or a failed deadline, so the fixture does not leak.
        service.close().await.unwrap();
        server.abort();
        let _ = server.await;
        assert!(result.unwrap().is_ok());
        let snapshot = state(&service).await;
        assert!(!snapshot.busy);
        assert_eq!(snapshot.error, None);
        assert!(snapshot.permission_request.is_none());
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while unsafe { libc::kill(pid, 0) } == 0 {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("MCP child survived cancellation or shutdown");
    }
}

#[tokio::test]
async fn compaction_keeps_transcript_and_sends_summary_without_tools() {
    let (_home, service, mock, server) = fixture("compaction", json!({"*":"allow"})).await;
    service
        .call("agent.prompt", json!({"text":"a".repeat(9000)}))
        .await
        .unwrap();
    wait_idle(&service).await;
    service
        .call("agent.prompt", json!({"text":"b".repeat(22000)}))
        .await
        .unwrap();
    wait_idle(&service).await;
    let state = state(&service).await;
    assert_eq!(state.error, None);
    assert!(
        state
            .items
            .iter()
            .any(|i| i.status.as_deref() == Some("compacted"))
    );
    assert_eq!(state.items[0].text.len(), 9000);
    assert_eq!(state.context_tokens, Some(40));
    let requests = mock.requests.lock().await;
    assert_eq!(requests.len(), 3);
    assert!(requests[1].get("tools").is_none());
    assert!(
        requests[2]["messages"].as_array().unwrap().iter().any(|m| {
            message_text(&m["content"]).contains("compacted into the following summary")
        })
    );
    drop(requests);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

async fn prompt_and_wait(service: &Service, text: &str) {
    service
        .call("agent.prompt", json!({"text":text}))
        .await
        .unwrap();
    wait_idle(service).await;
    assert_eq!(state(service).await.error, None);
}
/// Configure a small recent-token budget for the short-compaction fixtures.
async fn allow_short_compaction(service: &Service, home: &std::path::Path) {
    let file = home.join(".config/sparrow/config.json");
    let mut config: Value = serde_json::from_slice(&tokio::fs::read(&file).await.unwrap()).unwrap();
    config["compaction"]["keepRecentTokens"] = json!(1);
    tokio::fs::write(&file, serde_json::to_vec(&config).unwrap())
        .await
        .unwrap();
    service.call("agent.reload", json!({})).await.unwrap();
}

async fn wait_requests(mock: &MockState, count: usize) {
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        while mock.count.load(std::sync::atomic::Ordering::Relaxed) < count {
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn tool_calls_in_one_message_run_concurrently_and_keep_call_order() {
    let (home, service, mock, server) = fixture("parallel-tools", json!({"*":"allow"})).await;
    service
        .call("agent.prompt", json!({"text":"rendezvous"}))
        .await
        .unwrap();
    wait_idle(&service).await;
    let snapshot = state(&service).await;
    assert_eq!(snapshot.error, None);
    // Both commands reach their peer marker only while the other call is in flight;
    // a sequential batch fails the first command with `missing-peer`.
    for done in ["a.done", "b.done"] {
        assert_eq!(
            tokio::fs::read_to_string(home.path().join(done))
                .await
                .unwrap(),
            &done[..1]
        );
    }
    let tools: Vec<_> = snapshot
        .items
        .iter()
        .filter(|item| item.tool_name.is_some())
        .collect();
    assert_eq!(tools.len(), 2);
    assert!(tools[0].command.as_deref().unwrap().contains("a.started"));
    assert!(tools[1].command.as_deref().unwrap().contains("b.started"));
    assert!(
        tools
            .iter()
            .all(|item| item.status.as_deref() == Some("success"))
    );
    let requests = mock.requests.lock().await;
    assert_eq!(requests.len(), 2);
    let messages = requests[1]["messages"].as_array().unwrap();
    let assistant = messages
        .iter()
        .find(|message| message["role"] == "assistant")
        .unwrap();
    let calls: Vec<_> = assistant["tool_calls"]
        .as_array()
        .unwrap()
        .iter()
        .map(|call| call["id"].clone())
        .collect();
    assert_eq!(calls, vec![json!("call-a"), json!("call-b")]);
    let results: Vec<_> = messages
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| message["tool_call_id"].clone())
        .collect();
    assert_eq!(results, vec![json!("call-a"), json!("call-b")]);
    drop(requests);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}
#[tokio::test]
async fn batch_permissions_are_asked_before_any_tool_runs() {
    let (home, service, _, server) = fixture("parallel-permission", json!({"*":"ask"})).await;
    service
        .call("agent.prompt", json!({"text":"two prompts"}))
        .await
        .unwrap();
    let first = wait_permission(&service).await;
    assert_eq!(first.tool, shell_tool());
    assert!(
        first.input.contains("prompt-a.done"),
        "unexpected escalation input: {}",
        first.input
    );
    assert_eq!(first.justification.as_deref(), Some(FIXTURE_JUSTIFICATION));
    service
        .call(
            "permission.respond",
            json!({"id":first.id,"decision":"allow_once"}),
        )
        .await
        .unwrap();
    let second = wait_permission(&service).await;
    assert_ne!(second.id, first.id);
    assert_eq!(second.tool, shell_tool());
    assert!(
        second.input.contains("prompt-b.done"),
        "unexpected escalation input: {}",
        second.input
    );
    // The batch settles every approval before the first side effect runs.
    assert!(!home.path().join("prompt-a.done").exists());
    assert!(!home.path().join("prompt-b.done").exists());
    service
        .call(
            "permission.respond",
            json!({"id":second.id,"decision":"allow_once"}),
        )
        .await
        .unwrap();
    wait_idle(&service).await;
    let snapshot = state(&service).await;
    assert_eq!(snapshot.error, None);
    assert!(home.path().join("prompt-a.done").exists());
    assert!(home.path().join("prompt-b.done").exists());
    assert!(
        snapshot
            .items
            .iter()
            .filter(|item| item.tool_name.is_some())
            .all(|item| item.status.as_deref() == Some("success"))
    );
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn batch_session_approval_enables_full_access_for_remaining_calls() {
    let (home, service, _, server) = fixture("parallel-permission", json!({"*":"ask"})).await;
    service
        .call("agent.prompt", json!({"text":"approve the batch"}))
        .await
        .unwrap();
    let first = wait_permission(&service).await;
    assert_eq!(first.tool, super::tools::SHELL_TOOL);
    assert_eq!(first.justification.as_deref(), Some(FIXTURE_JUSTIFICATION));
    assert!(!home.path().join("prompt-a.done").exists());
    assert!(!home.path().join("prompt-b.done").exists());
    service
        .call(
            "permission.respond",
            json!({"id":first.id,"decision":"allow_session"}),
        )
        .await
        .unwrap();
    wait_idle(&service).await;
    let snapshot = state(&service).await;
    assert_eq!(snapshot.error, None);
    assert!(snapshot.permission_request.is_none());
    assert!(snapshot.full_access);
    assert_eq!(
        tokio::fs::read_to_string(home.path().join("prompt-a.done"))
            .await
            .unwrap(),
        "a"
    );
    assert_eq!(
        tokio::fs::read_to_string(home.path().join("prompt-b.done"))
            .await
            .unwrap(),
        "b"
    );
    assert!(
        snapshot
            .items
            .iter()
            .filter(|item| item.tool_name.is_some())
            .all(|item| item.status.as_deref() == Some("success"))
    );
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn completed_rounds_persist_work_duration_without_sending_it_to_the_model() {
    let (home, service, mock, server) = fixture("repeated-tool", json!({"*":"allow"})).await;
    for prompt in ["first", "second"] {
        prompt_and_wait(&service, prompt).await;
    }
    let snapshot = state(&service).await;
    let notices: Vec<_> = snapshot
        .items
        .iter()
        .filter(|item| item.status.as_deref() == Some("worked"))
        .collect();
    assert_eq!(notices.len(), 2);
    for notice in &notices {
        assert!(notice.finished_at.unwrap() >= notice.started_at.unwrap());
    }
    let store = super::session::Store::new(home.path(), home.path());
    let saved = store
        .load(Some(&snapshot.session_id))
        .await
        .unwrap()
        .unwrap();
    let first = notices[0];
    assert!(first.started_at.unwrap() <= saved.messages[1].started_at);
    assert!(first.finished_at.unwrap() >= saved.messages[3].finished_at.unwrap());
    assert_eq!(saved.items(), snapshot.items);
    assert!(mock.requests.lock().await.iter().all(|request| {
        !serde_json::to_string(request)
            .unwrap()
            .contains("Worked for")
    }));
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn tool_continuation_can_finish_after_more_than_256_rounds() {
    let (_home, service, mock, server) = fixture("many-tools", json!({"*":"allow"})).await;
    service
        .call("agent.prompt", json!({"text":"continue until done"}))
        .await
        .unwrap();
    let budget = std::time::Duration::from_secs(180);
    tokio::time::timeout(budget, async {
        while mock.count.load(std::sync::atomic::Ordering::Relaxed) < 261 {
            let snapshot = state(&service).await;
            assert!(
                snapshot.busy,
                "Stopped at {} requests: {:?}",
                mock.count.load(std::sync::atomic::Ordering::Relaxed),
                snapshot.error
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    // Hundreds of serialized file writes can finish well after the request
    // counter under a loaded full-suite run.
    wait_idle_budget(&service, std::time::Duration::from_secs(180)).await;
    let snapshot = state(&service).await;
    assert_eq!(snapshot.error, None);
    assert_eq!(mock.count.load(std::sync::atomic::Ordering::Relaxed), 261);
    assert_eq!(
        snapshot
            .items
            .iter()
            .rev()
            .find(|item| item.kind == crate::protocol::ItemKind::Assistant)
            .unwrap()
            .text,
        "done"
    );
    assert_eq!(
        snapshot.items.last().unwrap().status.as_deref(),
        Some("worked")
    );
    assert_eq!(
        snapshot
            .items
            .iter()
            .filter(|i| i.tool_name.is_some())
            .count(),
        260
    );
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn unlimited_tool_continuation_remains_cancellable() {
    let (_home, service, mock, server) = fixture("endless-tools", json!({"*":"allow"})).await;
    service
        .call("agent.prompt", json!({"text":"keep working"}))
        .await
        .unwrap();
    let budget = std::time::Duration::from_secs(180);
    tokio::time::timeout(budget, async {
        while mock.count.load(std::sync::atomic::Ordering::Relaxed) < 270 {
            let snapshot = state(&service).await;
            assert!(
                snapshot.busy,
                "Stopped at {} requests: {:?}",
                mock.count.load(std::sync::atomic::Ordering::Relaxed),
                snapshot.error
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        service.call("agent.cancel", json!({})),
    )
    .await
    .unwrap()
    .unwrap();
    wait_idle_budget(&service, std::time::Duration::from_secs(180)).await;
    let snapshot = state(&service).await;
    assert!(!snapshot.busy);
    assert_eq!(snapshot.error, None);
    assert!(snapshot.permission_request.is_none());
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn manual_compaction_ignores_automatic_settings_and_preserves_saved_history() {
    let (home, service, mock, server) = fixture("normal", json!({"*":"allow"})).await;
    let file = home.path().join(".config/sparrow/config.json");
    let mut config: Value = serde_json::from_slice(&tokio::fs::read(&file).await.unwrap()).unwrap();
    config["compaction"]["enabled"] = json!(false);
    // Use a small recent-token budget in this manual-compaction fixture.
    config["compaction"]["keepRecentTokens"] = json!(1);
    tokio::fs::write(&file, serde_json::to_vec(&config).unwrap())
        .await
        .unwrap();
    // Configuration is read at initialization, not hot-reloaded.
    service.close().await.unwrap();
    let service = Service::new(home.path().into(), home.path().into()).unwrap();
    initialize(&service).await;
    prompt_and_wait(&service, "first goal").await;
    prompt_and_wait(&service, "next step").await;
    let before = state(&service).await;
    assert!(
        before
            .items
            .iter()
            .all(|i| i.kind != crate::protocol::ItemKind::Notice
                || i.status.as_deref() == Some("worked"))
    );
    service
        .execute(crate::core::Operation::Compact)
        .await
        .unwrap();
    wait_idle(&service).await;
    let after = state(&service).await;
    assert_eq!(after.error, None);
    assert_eq!(after.session_id, before.session_id);
    assert_eq!(before.context_tokens, Some(40));
    assert_eq!(after.context_tokens, None);
    assert_eq!(
        serde_json::to_value(&after).unwrap()["contextTokens"],
        Value::Null
    );
    assert_eq!(&after.items[..before.items.len()], before.items.as_slice());
    assert_eq!(
        after.items.last().unwrap().status.as_deref(),
        Some("compacted")
    );
    let store = super::session::Store::new(home.path(), home.path());
    let saved = store.load(None).await.unwrap().unwrap();
    assert_eq!(saved.messages.len(), 4);
    // The second user turn is split: history and turn prefix are merged.
    assert!(saved.summary.is_empty());
    assert_eq!(saved.checkpoints.len(), 1);
    assert_eq!(saved.first_kept, saved.messages.len());
    let requests = mock.requests.lock().await;
    assert_eq!(requests.len(), 3);
    assert!(requests[2].get("tools").is_none());
    assert!(
        requests[2]["messages"][1]["content"]
            .as_str()
            .unwrap()
            .contains("first goal")
    );
    assert!(requests.iter().all(|r| !r.to_string().contains("/compact")));
    drop(requests);
    service.close().await.unwrap();
    let restored = Service::new(home.path().into(), home.path().into()).unwrap();
    restored
        .call("agent.initialize", json!({"resume":true}))
        .await
        .unwrap();
    assert_eq!(state(&restored).await.items, after.items);
    assert_eq!(state(&restored).await.context_tokens, None);
    restored.call("agent.reload", json!({})).await.unwrap();
    assert_eq!(state(&restored).await.context_tokens, None);
    prompt_and_wait(&restored, "continue").await;
    assert_eq!(state(&restored).await.context_tokens, Some(40));
    assert!(
        mock.requests.lock().await[3]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| {
                message_text(&m["content"]).contains("compacted into the following summary")
            })
    );
    restored.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn post_compaction_usage_stays_unknown_on_missing_usage_or_failure_until_a_measured_reply() {
    for mode in ["missing-usage-after-compaction", "error-after-compaction"] {
        let (home, service, _, server) = fixture(mode, json!({"*":"allow"})).await;
        allow_short_compaction(&service, home.path()).await;
        prompt_and_wait(&service, "first").await;
        assert_eq!(state(&service).await.context_tokens, Some(40));
        service.call("agent.compact", json!({})).await.unwrap();
        wait_idle(&service).await;
        assert_eq!(state(&service).await.context_tokens, None);
        service
            .call("agent.prompt", json!({"text":"unmeasured request"}))
            .await
            .unwrap();
        wait_idle(&service).await;
        assert_eq!(state(&service).await.context_tokens, None);
        assert_eq!(
            state(&service).await.error.is_some(),
            mode == "error-after-compaction"
        );
        prompt_and_wait(&service, "measured request").await;
        assert_eq!(state(&service).await.context_tokens, Some(40));
        service.close().await.unwrap();
        server.abort();
        let _ = server.await;
    }
}

#[tokio::test]
async fn post_compaction_tool_reply_restores_usage_before_permission_wait_and_turn_completion() {
    let (home, service, _, server) = fixture("tool-after-compaction", json!({"*":"ask"})).await;
    allow_short_compaction(&service, home.path()).await;
    prompt_and_wait(&service, "first").await;
    service.call("agent.compact", json!({})).await.unwrap();
    wait_idle(&service).await;
    assert_eq!(state(&service).await.context_tokens, None);
    service
        .call("agent.prompt", json!({"text":"next"}))
        .await
        .unwrap();
    let pending = wait_permission(&service).await;
    assert!(state(&service).await.busy);
    assert_eq!(state(&service).await.context_tokens, Some(25));
    service
        .call(
            "permission.respond",
            json!({"id":pending.id,"decision":"deny"}),
        )
        .await
        .unwrap();
    wait_idle(&service).await;
    assert_eq!(state(&service).await.context_tokens, Some(40));
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn automatic_compaction_shows_unknown_while_the_next_request_is_pending_or_cancelled() {
    let (_home, service, mock, server) =
        fixture("compaction-slow-next", json!({"*":"allow"})).await;
    prompt_and_wait(&service, &"a".repeat(9000)).await;
    assert_eq!(
        state(&service).await.context_tokens,
        Some(9010 + compaction_fixture_catalog_tokens())
    );
    service
        .call("agent.prompt", json!({"text":"b".repeat(22000)}))
        .await
        .unwrap();
    wait_requests(&mock, 3).await;
    let snapshot = state(&service).await;
    assert!(snapshot.busy);
    assert!(
        snapshot
            .items
            .iter()
            .any(|item| item.status.as_deref() == Some("compacted"))
    );
    assert_eq!(snapshot.context_tokens, None);
    service.call("agent.cancel", json!({})).await.unwrap();
    assert_eq!(state(&service).await.context_tokens, None);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn manual_compaction_rejects_an_empty_session_and_busy_generation() {
    let (_home, service, mock, server) = fixture("slow", json!({"*":"allow"})).await;
    assert!(
        service
            .call("agent.compact", json!({}))
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("No conversation")
    );
    assert!(state(&service).await.items.is_empty());
    assert!(!state(&service).await.busy);
    assert_eq!(mock.count.load(std::sync::atomic::Ordering::Relaxed), 0);
    service
        .call("agent.prompt", json!({"text":"wait"}))
        .await
        .unwrap();
    assert!(service.call("agent.compact", json!({})).await.is_err());
    assert_eq!(
        state(&service)
            .await
            .items
            .iter()
            .filter(|i| i.kind == crate::protocol::ItemKind::User)
            .count(),
        1
    );
    service.call("agent.cancel", json!({})).await.unwrap();
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn failed_manual_compaction_keeps_the_previous_summary_and_boundary() {
    let (home, service, mock, server) = fixture("summary-error", json!({"*":"allow"})).await;
    allow_short_compaction(&service, home.path()).await;
    prompt_and_wait(&service, "first").await;
    prompt_and_wait(&service, "second").await;
    service.call("agent.compact", json!({})).await.unwrap();
    wait_idle(&service).await;
    assert_eq!(state(&service).await.error, None);
    prompt_and_wait(&service, "third").await;
    let store = super::session::Store::new(home.path(), home.path());
    let before = store.load(None).await.unwrap().unwrap();
    service.call("agent.compact", json!({})).await.unwrap();
    wait_idle(&service).await;
    let snapshot = state(&service).await;
    assert!(snapshot.error.is_some());
    assert!(
        snapshot
            .items
            .iter()
            .any(|item| item.status.as_deref() == Some("compactionError"))
    );
    assert_eq!(
        snapshot
            .items
            .iter()
            .filter(|item| item.status.as_deref() == Some("retryError"))
            .count(),
        3
    );
    assert!(
        snapshot
            .error
            .as_deref()
            .unwrap()
            .contains("mock summary failure")
    );
    let after = store.load(None).await.unwrap().unwrap();
    assert!(
        !serde_json::to_string(&after)
            .unwrap()
            .contains("mock summary failure")
    );
    assert_eq!(after.summary, before.summary);
    assert_eq!(after.first_kept, before.first_kept);
    assert_eq!(after.messages.len(), before.messages.len());
    assert_eq!(snapshot.context_tokens, Some(40));
    // Four successful requests, then a failed summary plus three retries for
    // the missing-status provider error. No failed summary becomes history.
    assert_eq!(mock.count.load(std::sync::atomic::Ordering::Relaxed), 8);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn incomplete_summaries_preserve_previous_context_images_and_usage() {
    for mode in [
        "summary-length",
        "json-summary-length",
        "summary-filtered",
        "json-summary-filtered",
        "summary-tool",
        "json-summary-tool",
        "json-summary-legacy-tool",
        "summary-missing-finish",
        "json-summary-missing-finish",
    ] {
        let (home, service, mock, server) = fixture(mode, json!({"*":"allow"})).await;
        allow_short_compaction(&service, home.path()).await;
        let (config, models) = super::config::load(home.path()).await.unwrap();
        let selection = models.default_selection(&config).unwrap();
        let mut before = super::session::Session::new(home.path(), &selection, String::new());
        for text in ["first", "second"] {
            before
                .messages
                .push(super::session::Message::user(text.into()));
            before.messages.push(super::session::Message {
                text: "complete reply".into(),
                finished_at: Some(super::session::now()),
                tokens: Some(40),
                ..super::session::Message::assistant()
            });
        }
        before.summary = "previous complete summary".into();
        before.first_kept = 1;
        before.messages[1].images = vec![
            json!({"type":"image_url","image_url":{"url":"data:image/png;base64,cHJpdmF0ZQ=="}}),
        ];
        let store = super::session::Store::new(home.path(), home.path());
        store.save(&before).await.unwrap();
        service
            .call("session.resume", json!({"id":before.id}))
            .await
            .unwrap();
        service.call("agent.compact", json!({})).await.unwrap();
        wait_idle(&service).await;
        let snapshot = state(&service).await;
        let after = store.load(None).await.unwrap().unwrap();
        service.close().await.unwrap();
        server.abort();
        let _ = server.await;
        assert!(snapshot.error.is_some(), "{mode}");
        let requests = mock.requests.lock().await;
        if mode == "summary-length" {
            assert_eq!(
                requests
                    .iter()
                    .map(|r| r["max_tokens"].as_u64().unwrap())
                    .collect::<Vec<_>>(),
                vec![819, 1638, 3276, 4096],
                "{mode}"
            );
        } else if !mode.ends_with("missing-finish") || mode.starts_with("json-") {
            // Content filtering, tools and malformed JSON are not budget errors.
            assert_eq!(requests.len(), 1, "{mode}");
        }
        drop(requests);
        // Exhausted retries add runtime notices after the compaction failure.
        assert!(
            snapshot
                .items
                .iter()
                .any(|item| item.status.as_deref() == Some("compactionError")),
            "{mode}"
        );
        let retry_notices = snapshot
            .items
            .iter()
            .filter(|item| item.status.as_deref() == Some("retryError"))
            .count();
        assert_eq!(
            retry_notices,
            if mode.ends_with("missing-finish") && !mode.starts_with("json-") {
                3
            } else {
                0
            },
            "{mode}"
        );
        assert_eq!(after.summary, before.summary, "{mode}");
        assert_eq!(after.first_kept, before.first_kept, "{mode}");
        assert_eq!(
            serde_json::to_value(&after.messages).unwrap(),
            serde_json::to_value(&before.messages).unwrap(),
            "{mode}"
        );
        assert_eq!(snapshot.context_tokens, Some(40), "{mode}");
        assert!(!home.path().join("should-not-exist").exists());
    }
}

#[tokio::test]
async fn complete_stream_summary_is_committed_without_an_extra_reply() {
    let (home, service, mock, server) = fixture("summary-success", json!({"*":"allow"})).await;
    allow_short_compaction(&service, home.path()).await;
    prompt_and_wait(&service, "first").await;
    service.call("agent.compact", json!({})).await.unwrap();
    wait_idle(&service).await;
    let snapshot = state(&service).await;
    let saved = super::session::Store::new(home.path(), home.path())
        .load(None)
        .await
        .unwrap()
        .unwrap();
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
    assert_eq!(snapshot.error, None);
    assert_eq!(snapshot.context_tokens, None);
    assert_eq!(
        snapshot.items.last().unwrap().status.as_deref(),
        Some("compacted")
    );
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
    assert_eq!(saved.first_kept, saved.messages.len());
    assert_eq!(saved.messages.len(), 2);
    assert_eq!(mock.count.load(std::sync::atomic::Ordering::Relaxed), 2);
}

#[tokio::test]
async fn manual_summary_preserves_fixed_thinking_selection() {
    let (home, service, mock, server) = fixture("slow-summary", json!({"*":"allow"})).await;
    allow_short_compaction(&service, home.path()).await;
    prompt_and_wait(&service, "first").await;
    let (_, models) = super::config::load(home.path()).await.unwrap();
    tokio::fs::write(
        home.path().join(".config/sparrow/models.json"),
        serde_json::to_vec(&models).unwrap(),
    )
    .await
    .unwrap();
    service.call("agent.reload", json!({})).await.unwrap();
    service.call("agent.compact", json!({})).await.unwrap();
    wait_requests(&mock, 2).await;
    service.call("thinking.cycle", json!({})).await.unwrap();
    let request = mock.requests.lock().await[1].clone();
    service.call("agent.cancel", json!({})).await.unwrap();
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
    assert_eq!(request["messages"][0]["role"], "system");
    assert_eq!(request["reasoning_effort"], "none");
    assert_eq!(request["max_tokens"], 819);
    for field in ["tools", "max_completion_tokens", "store"] {
        assert!(request.get(field).is_none(), "{field}");
    }
}

#[tokio::test]
async fn empty_manual_summary_is_an_error_and_does_not_discard_messages() {
    let (home, service, mock, server) = fixture("empty-summary", json!({"*":"allow"})).await;
    allow_short_compaction(&service, home.path()).await;
    prompt_and_wait(&service, "first").await;
    service.call("agent.compact", json!({})).await.unwrap();
    wait_idle(&service).await;
    assert!(
        state(&service)
            .await
            .error
            .as_deref()
            .unwrap()
            .contains("empty summary")
    );
    let store = super::session::Store::new(home.path(), home.path());
    let saved = store.load(None).await.unwrap().unwrap();
    assert_eq!(saved.first_kept, 0);
    assert!(saved.summary.is_empty());
    assert_eq!(saved.messages.len(), 2);
    assert_eq!(mock.count.load(std::sync::atomic::Ordering::Relaxed), 2);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn manual_compaction_is_cancellable_and_does_not_continue_generation() {
    let (home, service, mock, server) = fixture("slow-summary", json!({"*":"allow"})).await;
    allow_short_compaction(&service, home.path()).await;
    prompt_and_wait(&service, "first").await;
    service.call("agent.compact", json!({})).await.unwrap();
    wait_requests(&mock, 2).await;
    assert_eq!(
        state(&service)
            .await
            .items
            .last()
            .unwrap()
            .status
            .as_deref(),
        Some("compacting")
    );
    assert!(service.call("session.new", json!({})).await.is_err());
    assert!(
        service
            .call("agent.prompt", json!({"text":"not submitted"}))
            .await
            .is_err()
    );
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        service.call("agent.cancel", json!({})),
    )
    .await
    .unwrap()
    .unwrap();
    let snapshot = state(&service).await;
    assert!(!snapshot.busy);
    assert_eq!(snapshot.error, None);
    assert_eq!(snapshot.context_tokens, Some(40));
    assert_eq!(
        snapshot.items.last().unwrap().status.as_deref(),
        Some("compactionError")
    );
    assert!(snapshot.items.last().unwrap().finished_at.is_some());
    let saved = super::session::Store::new(home.path(), home.path())
        .load(None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.first_kept, 0);
    assert!(saved.summary.is_empty());
    assert_eq!(saved.messages.len(), 2);
    assert_eq!(mock.count.load(std::sync::atomic::Ordering::Relaxed), 2);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn dropped_cancel_request_does_not_detach_generation_from_shutdown() {
    let (_home, service, _, server) = fixture("slow", json!({"*":"allow"})).await;
    service
        .call("agent.prompt", json!({"text":"wait"}))
        .await
        .unwrap();
    {
        let mut cancellation = Box::pin(service.call("agent.cancel", json!({})));
        assert!(futures_util::poll!(cancellation.as_mut()).is_pending());
        // Simulate an HTTP client or TUI disappearing while cancellation is pending.
    }
    tokio::time::timeout(std::time::Duration::from_secs(2), service.close())
        .await
        .unwrap()
        .unwrap();
    assert!(!state(&service).await.busy);
    assert!(state(&service).await.permission_request.is_none());
    server.abort();
    let _ = server.await;
}
#[tokio::test]
async fn cancels_hanging_model_without_waiting_for_http_timeout() {
    let (_home, service, _, server) = fixture("slow", json!({"*":"allow"})).await;
    service
        .call("agent.prompt", json!({"text":"wait"}))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    let cancelled_at = super::session::now();
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        service.call("agent.cancel", json!({})),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!state(&service).await.busy);
    assert_eq!(state(&service).await.error, None);
    if let Response::Sessions(sessions) = service.call("session.list", json!({})).await.unwrap() {
        assert_eq!(sessions.len(), 1);
        assert!(sessions[0].updated_at >= cancelled_at as f64);
    } else {
        panic!("Expected session summaries");
    }
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}
