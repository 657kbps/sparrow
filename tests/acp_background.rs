//! Background shell commands remain manageable after the foreground ACP turn ends.
mod common;
use common::{Core, SHELL_BG_READY, SHELL_TOOL};
use serde_json::{Value, json};

#[tokio::test]
async fn shell_tasks_survive_turns_and_can_be_stopped_by_clients() {
    let home = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = axum::Router::new().route("/chat/completions", axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
        async move {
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
            let call = if last["role"] == "user" && prompt == "shell" {
                Some((SHELL_TOOL, json!({"command":SHELL_BG_READY,"background":true})))
            } else { None };
            let (delta, reason) = if let Some((name, args)) = call {
                (json!({"tool_calls":[{"index":0,"id":"same-model-call-id","type":"function","function":{"name":name,"arguments":args.to_string()}}]}), "tool_calls")
            } else { (json!({"content":"finished"}), "stop") };
            ([ ("content-type", "text/event-stream") ], format!("data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]}),
                json!({"choices":[{"index":0,"delta":{},"finish_reason":reason}]})))
        }
    }));
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let config = home.path().join(".config/sparrow");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("config.json"),
        serde_json::to_vec(&json!({
            "defaultModel":"test/test/off","compaction":{"enabled":false}
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(config.join("models.json"), serde_json::to_vec(&json!({"providers":{"test":{
        "api":"openai-completions","baseUrl":format!("http://{address}"),"models":[{"id":"test","name":"test","reasoning":false,"contextWindow":100000,"maxTokens":10000}]
    }}})).unwrap()).unwrap();
    let mut core = Core::start(home.path()).await;
    let id = core.new_session(home.path()).await;
    let result = core
        .call(
            "session/prompt",
            json!({"sessionId":id,"prompt":[{"type":"text","text":"shell"}]}),
        )
        .await;
    assert_eq!(result["stopReason"], "end_turn");
    let state = core.extension(&id, json!({"type":"state"})).await;
    let tasks = state["backgroundTasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 1);
    let shell = tasks
        .iter()
        .find(|task| task["kind"] == SHELL_TOOL)
        .unwrap();
    let task_id = shell["id"].as_str().unwrap();

    // Reject an unknown handle without disturbing the running command.
    let reject_stop = core
        .request(
            "_sparrow/session",
            json!({"sessionId":id,"action":{"type":"stop_background","id":"00000000-0000-0000-0000-000000000000"}}),
        )
        .await;
    let response = core.response(reject_stop).await;
    assert!(response.get("error").is_some(), "{response}");
    let check_state = core.extension(&id, json!({"type":"state"})).await;
    assert_eq!(check_state["backgroundTasks"].as_array().unwrap().len(), 1);
    assert!(
        check_state["backgroundTasks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|task| task["id"] == task_id
                && task["kind"] == SHELL_TOOL
                && task["status"] == "running")
    );

    core.extension(&id, json!({"type":"stop_background","id":task_id}))
        .await;
    assert_eq!(
        core.extension(&id, json!({"type":"state"})).await["backgroundTasks"],
        json!([])
    );
    core.stop().await;
    server.abort();
}
