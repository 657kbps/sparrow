//! Foreground ACP cancellation and steering preserve background shell commands.
mod common;
use common::{Core, SHELL_BG_READY, SHELL_PARENT_READY, SHELL_TOOL};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

fn prompt(id: &str, text: &str) -> Value {
    json!({"sessionId":id,"prompt":[{"type":"text","text":text}]})
}

async fn wait_file(path: &Path) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !path.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("Timed out waiting for {}", path.display()));
}

async fn assert_abort_preserves_background_shell() {
    let home = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = axum::Router::new().route(
        "/chat/completions",
        axum::routing::post(|axum::Json(body): axum::Json<Value>| async move {
            let last = body["messages"].as_array().unwrap().last().unwrap();
            let prompt = last["content"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| {
                    last["content"]
                        .as_array()
                        .and_then(|parts| parts.last())
                        .and_then(|part| part["text"].as_str())
                        .map(str::to_owned)
                })
                .unwrap_or_default();
            let call = if last["role"] == "user" {
                match prompt.as_str() {
                    "shell" => Some((
                        SHELL_TOOL,
                        json!({"command":SHELL_BG_READY,"background":true}),
                    )),
                    "hold-parent" => Some((
                        SHELL_TOOL,
                        json!({"command":SHELL_PARENT_READY}),
                    )),
                    _ => None,
                }
            } else {
                None
            };
            let (delta, reason) = if let Some((name, args)) = call {
                (
                    json!({"tool_calls":[{"index":0,"id":"call","type":"function","function":{"name":name,"arguments":args.to_string()}}]}),
                    "tool_calls",
                )
            } else {
                (json!({"content":"finished"}), "stop")
            };
            (
                [("content-type", "text/event-stream")],
                format!(
                    "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                    json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]}),
                    json!({"choices":[{"index":0,"delta":{},"finish_reason":reason}]})
                ),
            )
        }),
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let config = home.path().join(".config/sparrow");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("config.json"),
        serde_json::to_vec(&json!({
            "defaultModel":"test/test/off",
            "compaction":{"enabled":false}
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        config.join("models.json"),
        serde_json::to_vec(&json!({"providers":{"test":{
            "api":"openai-completions","baseUrl":format!("http://{address}"),
            "models":[{"id":"test","name":"test","reasoning":false,"contextWindow":100000,"maxTokens":10000}]
        }}}))
        .unwrap(),
    )
    .unwrap();
    let mut core = Core::start(home.path()).await;
    let id = core.new_session(home.path()).await;
    core.call("session/prompt", prompt(&id, "shell")).await;
    wait_file(&home.path().join("shell-ready")).await;
    // Steering cancels only the foreground turn.
    let original = core
        .request("session/prompt", prompt(&id, "hold-parent"))
        .await;
    core.approve_next_permission().await;
    wait_file(&home.path().join("parent-ready")).await;
    let steered = core
        .extension(&id, json!({"type":"steer","text":"replacement"}))
        .await;
    assert_eq!(steered["stopReason"], "end_turn");
    assert_eq!(
        core.response(original).await["result"]["stopReason"],
        "cancelled"
    );
    let state = core.extension(&id, json!({"type":"state"})).await;
    assert_eq!(state["backgroundTasks"].as_array().unwrap().len(), 1);
    assert_eq!(state["backgroundTasks"][0]["kind"], SHELL_TOOL);
    assert_eq!(state["backgroundTasks"][0]["status"], "running");
    let shell_id = state["backgroundTasks"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    std::fs::remove_file(home.path().join("parent-ready")).unwrap();

    let turn = core
        .request("session/prompt", prompt(&id, "hold-parent"))
        .await;
    core.approve_next_permission().await;
    wait_file(&home.path().join("parent-ready")).await;
    core.send(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":id}}))
        .await;
    let response = core.response(turn).await;
    assert_eq!(response["result"]["stopReason"], "cancelled", "{response}");
    let state = core.extension(&id, json!({"type":"state"})).await;
    assert_eq!(state["busy"], false);
    assert!(state["permissionRequest"].is_null());
    assert_eq!(state["fullAccess"], false);
    let tasks = state["backgroundTasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0]["id"], shell_id);
    assert_eq!(tasks[0]["kind"], SHELL_TOOL);
    assert_eq!(tasks[0]["status"], "running");
    assert!(!home.path().join("parent-effect.txt").exists());
    core.extension(&id, json!({"type":"stop_background","id":shell_id}))
        .await;
    assert_eq!(
        core.extension(&id, json!({"type":"state"})).await["backgroundTasks"],
        json!([])
    );
    core.stop().await;
    server.abort();
}

#[tokio::test]
async fn session_cancel_preserves_background_shells() {
    assert_abort_preserves_background_shell().await;
}
