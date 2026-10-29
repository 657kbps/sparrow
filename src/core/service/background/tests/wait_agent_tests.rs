//! A progress sentence, model response or tool result is not an agent turn end.
use super::*;
use axum::{body::Body, response::IntoResponse};
use futures_util::StreamExt;
use std::convert::Infallible;
use tokio::sync::Notify;

pub(super) const PROGRESS: &str = "I have an initial finding; checking it before concluding.";
pub(super) const FINAL_REPLY: &str = "Verified final report.";

#[derive(Clone, Default)]
pub(super) struct StreamGates {
    pub(super) tool_call: Arc<Notify>,
    pub(super) final_reply: Arc<Notify>,
    pub(super) truncate: Arc<std::sync::atomic::AtomicBool>,
}

pub(super) async fn progress_fixture() -> (
    tempfile::TempDir,
    Service,
    StreamGates,
    tokio::task::JoinHandle<()>,
) {
    let (home, service, _requests, original_server) = fixture(json!({"*":"allow"})).await;
    let gates = StreamGates::default();
    let handler_gates = gates.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(body): Json<Value>| {
            let gates = handler_gates.clone();
            async move {
                let after_tools = body["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|message| message["role"] == "tool");
                let (text, delta, reason, gate) = if after_tools {
                    let finish = if gates.truncate.load(std::sync::atomic::Ordering::Relaxed) { "length" } else { "stop" };
                    (FINAL_REPLY, json!({}), finish, gates.final_reply)
                } else if gates.truncate.load(std::sync::atomic::Ordering::Relaxed) {
                    (PROGRESS, json!({}), "length", gates.tool_call)
                } else {
                    let command = if cfg!(windows) {
                        "Set-Content -NoNewline wait-agent-tool-started -Value ready; while (-not (Test-Path wait-agent-tool-release)) { Start-Sleep -Milliseconds 10 }; [Console]::Write('checked')"
                    } else {
                        "printf ready > wait-agent-tool-started; while test ! -f wait-agent-tool-release; do sleep 0.01; done; printf checked"
                    };
                    let arguments = json!({"command":command}).to_string();
                    (
                        PROGRESS,
                        json!({"tool_calls":[{"index":0,"id":"verify","type":"function","function":{"name":tools::SHELL_TOOL,"arguments":arguments}}]}),
                        "tool_calls",
                        gates.tool_call,
                    )
                };
                let progress = format!(
                    "data: {}\n\n",
                    json!({"choices":[{"index":0,"delta":{"content":text},"finish_reason":null}]})
                );
                let end = format!(
                    "data: {}\n\ndata: [DONE]\n\n",
                    json!({"choices":[{"index":0,"delta":delta,"finish_reason":reason}],"usage":{"prompt_tokens":20,"completion_tokens":5}})
                );
                let chunks = futures_util::stream::iter([Ok::<_, Infallible>(progress)]).chain(
                    futures_util::stream::once(async move {
                        gate.notified().await;
                        Ok::<_, Infallible>(end)
                    }),
                );
                (
                    [("content-type", "text/event-stream")],
                    Body::from_stream(chunks),
                )
                    .into_response()
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let path = home.path().join(".config/sparrow/models.json");
    let mut models: Value = serde_json::from_slice(&tokio::fs::read(&path).await.unwrap()).unwrap();
    models["providers"]["test"]["baseUrl"] = json!(url);
    tokio::fs::write(&path, serde_json::to_vec(&models).unwrap())
        .await
        .unwrap();
    service.execute(Operation::Reload).await.unwrap();
    original_server.abort();
    (home, service, gates, server)
}

pub(super) async fn start_progress_agent(service: &Service) -> String {
    let id = tool(
        service,
        "spawn_agent",
        json!({"message":"verify the finding","tools":[tools::SHELL_TOOL],"writable_paths":[],"mcp_servers":[]}),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(async || {
        tool(service, "view_agent", json!({"id":id})).await["agents"][0]["output"] == PROGRESS
    })
    .await;
    id
}

pub(super) async fn assert_still_waiting(waiter: &mut tokio::task::JoinHandle<Result<ToolOutput>>) {
    assert!(
        tokio::time::timeout(Duration::from_millis(150), waiter)
            .await
            .is_err(),
        "progress must not be returned as a completed agent turn"
    );
}

#[tokio::test]
async fn default_wait_agent_ignores_progress_tools_and_partial_final_reply() {
    let (home, service, gates, server) = progress_fixture().await;
    let id = start_progress_agent(&service).await;
    let mut waiter = {
        let service = service.clone();
        let id = id.clone();
        tokio::spawn(async move {
            service
                .background_tool(
                    "wait_agent",
                    // Even a supplied deadline is ignored unless bounded waiting
                    // is explicitly requested with until_done=false.
                    json!({"ids":[id],"timeout_ms":0}),
                    &CancellationToken::new(),
                )
                .await
        })
    };
    // The first sentence has arrived, but this model response is still open.
    assert_still_waiting(&mut waiter).await;
    gates.tool_call.notify_one();
    until(async || home.path().join("wait-agent-tool-started").exists()).await;
    let during_tool = tool(&service, "view_agent", json!({"id":id})).await;
    assert_eq!(during_tool["agents"][0]["status"], "running");
    assert_eq!(during_tool["agents"][0]["output"], PROGRESS);
    assert_eq!(
        during_tool["agents"][0]["progress"]["phase"],
        "tool_execution"
    );
    // A complete model response containing text and a tool call is not a turn end.
    assert_still_waiting(&mut waiter).await;
    tokio::fs::write(home.path().join("wait-agent-tool-release"), "go")
        .await
        .unwrap();
    until(async || {
        tool(&service, "view_agent", json!({"id":id})).await["agents"][0]["output"] == FINAL_REPLY
    })
    .await;
    let unfinished = tool(&service, "view_agent", json!({"id":id})).await;
    assert_eq!(unfinished["agents"][0]["status"], "running");
    assert!(unfinished["agents"][0]["reply_path"].is_null());
    assert!(unfinished["agents"][0]["transcript_path"].is_null());
    // Even final-looking text must wait for the stream finish and service cleanup.
    assert_still_waiting(&mut waiter).await;
    gates.final_reply.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let result = json(&result.text);
    let agent = &result["agents"][0];
    assert_eq!(result["timed_out"], false);
    assert_eq!(agent["status"], "completed");
    assert_eq!(agent["output"], FINAL_REPLY);
    assert_eq!(agent["tool_results"]["completed"], 1);
    assert!(Path::new(agent["reply_path"].as_str().unwrap()).is_file());
    assert!(Path::new(agent["transcript_path"].as_str().unwrap()).is_file());
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn bounded_wait_agent_explicitly_reports_an_unfinished_draft_as_timed_out() {
    let (_home, service, _gates, server) = progress_fixture().await;
    let id = start_progress_agent(&service).await;
    let result = tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"until_done":false,"timeout_ms":0}),
    )
    .await;
    assert_eq!(result["timed_out"], true);
    assert_eq!(result["agents"][0]["status"], "running");
    assert_eq!(result["agents"][0]["output"], PROGRESS);
    assert!(result["agents"][0]["reply_path"].is_null());
    assert!(result["agents"][0]["transcript_path"].is_null());
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn cancelling_default_wait_agent_does_not_cancel_the_subagent() {
    let (_home, service, _gates, server) = progress_fixture().await;
    let id = start_progress_agent(&service).await;
    let cancel = CancellationToken::new();
    let mut waiter = {
        let service = service.clone();
        let id = id.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move {
            service
                .background_tool("wait_agent", json!({"ids":[id]}), &cancel)
                .await
        })
    };
    assert_still_waiting(&mut waiter).await;
    cancel.cancel();
    assert!(
        tokio::time::timeout(Duration::from_secs(5), waiter)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    assert_eq!(
        tool(&service, "view_agent", json!({"id":id})).await["agents"][0]["status"],
        "running"
    );
    service.close().await.unwrap();
    server.abort();
}
