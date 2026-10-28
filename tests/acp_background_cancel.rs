//! Explicit ACP aborts stop running subagents; steering preserves background work.
mod common;
use common::{Core, SHELL_BG_READY, SHELL_HOLD_CHILD, SHELL_PARENT_READY, SHELL_TOOL};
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

async fn wait_agent_status(core: &mut Core, id: &str, status: &str) -> Value {
    let result = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state = core.extension(id, json!({"type":"state"})).await;
            if state["backgroundTasks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|task| task["kind"] == "agent" && task["status"] == status)
            {
                return state;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    if result.is_err() {
        core.stop().await;
    }
    result.unwrap_or_else(|_| panic!("Subagent did not reach {status}"))
}

async fn assert_abort_stops_running_agents(cancel_permission: bool) {
    let home = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = axum::Router::new().route(
        "/chat/completions",
        axum::routing::post(|axum::Json(body): axum::Json<Value>| async move {
            let last = body["messages"].as_array().unwrap().last().unwrap();
            let call = if last["role"] == "user" {
                match last["content"].as_str().unwrap_or_default() {
                    "shell" => Some((
                        SHELL_TOOL,
                        json!({"command":SHELL_BG_READY,"background":true}),
                    )),
                    "delegate-idle" => Some(("spawn_agent", json!({"message":"answer"}))),
                    "delegate" => Some(("spawn_agent", json!({"message":"hold-child"}))),
                    "hold-child" => Some((
                        SHELL_TOOL,
                        json!({"command":SHELL_HOLD_CHILD}),
                    )),
                    "hold-parent" => Some((
                        SHELL_TOOL,
                        json!({"command":SHELL_PARENT_READY}),
                    )),
                    "ask-parent" => Some((
                        "write",
                        json!({"path":"parent-effect.txt","content":"must not execute","sandbox_permissions":"danger-full-access","justification":"foreground approval cancelled during abort"}),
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
    core.call("session/prompt", prompt(&id, "delegate-idle"))
        .await;
    let state = wait_agent_status(&mut core, &id, "completed").await;
    let idle_id = state["backgroundTasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|task| task["kind"] == "agent")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    core.call("session/prompt", prompt(&id, "delegate")).await;
    wait_file(&home.path().join("child-ready")).await;

    // Steering cancels only the foreground turn, not the child's current work.
    let original = core
        .request("session/prompt", prompt(&id, "hold-parent"))
        .await;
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
    assert!(
        state["backgroundTasks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|task| {
                task["kind"] == "agent" && task["id"] != idle_id && task["status"] == "running"
            })
    );
    std::fs::remove_file(home.path().join("parent-ready")).unwrap();

    let text = if cancel_permission {
        "ask-parent"
    } else {
        "hold-parent"
    };
    let turn = core.request("session/prompt", prompt(&id, text)).await;
    if cancel_permission {
        let permission = loop {
            let event = core.read().await;
            if event["method"] == "session/request_permission" {
                break event;
            }
            core.events.push(event);
        };
        assert!(permission["params"]["_meta"]["sparrow/request"]["agentId"].is_null());
        assert!(
            permission["params"]["_meta"]["sparrow/request"]["justification"]
                .as_str()
                .is_some_and(|justification| !justification.trim().is_empty())
        );
        core.send(json!({"jsonrpc":"2.0","id":permission["id"],"result":{"outcome":{"outcome":"cancelled"}}}))
            .await;
    } else {
        wait_file(&home.path().join("parent-ready")).await;
        core.send(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":id}}))
            .await;
    }
    let response = core.response(turn).await;
    assert_eq!(response["result"]["stopReason"], "cancelled", "{response}");
    let state = wait_agent_status(&mut core, &id, "cancelled").await;
    assert_eq!(state["busy"], false);
    assert!(state["permissionRequest"].is_null());
    let tasks = state["backgroundTasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 3);
    assert!(
        tasks
            .iter()
            .any(|task| task["id"] == idle_id && task["status"] == "completed")
    );
    assert!(
        tasks
            .iter()
            .any(|task| task["kind"] == SHELL_TOOL && task["status"] == "running")
    );
    assert!(!home.path().join("parent-effect.txt").exists());
    std::fs::write(home.path().join("release-child"), "").unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!home.path().join("leaked-child").exists());
    core.stop().await;
    server.abort();
}

#[tokio::test]
async fn session_cancel_interrupts_agents_but_preserves_idle_agents_and_parent_shells() {
    assert_abort_stops_running_agents(false).await;
}

#[tokio::test]
async fn cancelled_foreground_permission_interrupts_agents_but_preserves_parent_shells() {
    assert_abort_stops_running_agents(true).await;
}
