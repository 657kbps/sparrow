//! Background child approvals continue after the foreground ACP turn ends.
mod common;
use common::{Core, SHELL_BG_READY, SHELL_TOOL};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::sync::Notify;

#[tokio::test]
async fn child_permissions_outlive_turns_and_shell_tasks_can_be_cancelled_by_clients() {
    let home = tempfile::tempdir().unwrap();
    let child_gate = Arc::new(Notify::new());
    let gate = child_gate.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = axum::Router::new().route("/chat/completions", axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
        let gate = gate.clone();
        async move {
            let last = body["messages"].as_array().unwrap().last().unwrap();
            let prompt = last["content"].as_str().unwrap_or_default();
            let call = if last["role"] == "user" && prompt == "delegate" {
                Some(("spawn_agent", json!({"message":"write-child"})))
            } else if last["role"] == "user" && prompt == "write-child" {
                gate.notified().await;
                Some(("write", json!({"path":"child-effect.txt","content":"approved child","sandbox_permissions":"danger-full-access","justification":"child requests one-call escalation after the foreground turn"})))
            } else if last["role"] == "user" && prompt == "shell" {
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
            json!({"sessionId":id,"prompt":[{"type":"text","text":"delegate"}]}),
        )
        .await;
    assert_eq!(result["stopReason"], "end_turn");
    assert!(!home.path().join("child-effect.txt").exists());
    child_gate.notify_one();
    let permission = loop {
        let event = core.read().await;
        if event["method"] == "session/request_permission" {
            break event;
        }
        core.events.push(event);
    };
    let request = &permission["params"]["_meta"]["sparrow/request"];
    assert!(
        request["justification"]
            .as_str()
            .is_some_and(|justification| !justification.trim().is_empty()),
        "background escalation must expose its justification: {permission}"
    );
    let agent_id = request["agentId"].as_str().unwrap().to_owned();
    assert!(
        permission["params"]["toolCall"]["toolCallId"]
            .as_str()
            .unwrap()
            .starts_with(&format!("agent:{agent_id}:"))
    );
    core.send(json!({"jsonrpc":"2.0","id":permission["id"],"result":{"outcome":{"outcome":"selected","optionId":"allow_once"}}})).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state = core.extension(&id, json!({"type":"state"})).await;
            if state["backgroundTasks"][0]["status"] == "completed" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(home.path().join("child-effect.txt")).unwrap(),
        "approved child"
    );
    // Reject wrong-kind cancellation without side effects.
    let reject_stop = core
        .request(
            "_sparrow/session",
            json!({"sessionId":id,"action":{"type":"stop_background","id":agent_id}}),
        )
        .await;
    let response = core.response(reject_stop).await;
    assert!(response.get("error").is_some(), "{response}");
    let state = core.extension(&id, json!({"type":"state"})).await;
    assert_eq!(state["backgroundTasks"][0]["id"], agent_id);
    assert_eq!(state["backgroundTasks"][0]["status"], "completed");

    core.extension(&id, json!({"type":"close_agent","id":agent_id}))
        .await;
    let closed = core.extension(&id, json!({"type":"state"})).await;
    assert_eq!(closed["backgroundTasks"].as_array().unwrap().len(), 1);
    assert_eq!(closed["backgroundTasks"][0]["id"], agent_id);
    assert_eq!(closed["backgroundTasks"][0]["kind"], "agent");
    assert_eq!(closed["backgroundTasks"][0]["status"], "closed");

    core.call(
        "session/prompt",
        json!({"sessionId":id,"prompt":[{"type":"text","text":"shell"}]}),
    )
    .await;
    let state = core.extension(&id, json!({"type":"state"})).await;
    let tasks = state["backgroundTasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 2);
    let shell = tasks
        .iter()
        .find(|task| task["kind"] == SHELL_TOOL)
        .unwrap();
    let task_id = shell["id"].as_str().unwrap();

    // Reject wrong-kind cancellation without side effects.
    let reject_close = core
        .request(
            "_sparrow/session",
            json!({"sessionId":id,"action":{"type":"close_agent","id":task_id}}),
        )
        .await;
    let response = core.response(reject_close).await;
    assert!(response.get("error").is_some(), "{response}");
    let check_state = core.extension(&id, json!({"type":"state"})).await;
    assert_eq!(check_state["backgroundTasks"].as_array().unwrap().len(), 2);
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
        closed["backgroundTasks"]
    );
    core.stop().await;
    server.abort();
}
