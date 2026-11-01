use super::*;
use crate::core::{
    Operation,
    session::{Message, ToolCall},
};
use axum::{Json, Router, routing::post};

mod optimization_tests;
mod output_tests;

async fn fixture(
    _options: Value,
) -> (
    tempfile::TempDir,
    Service,
    Arc<tokio::sync::Mutex<Vec<Value>>>,
    tokio::task::JoinHandle<()>,
) {
    let home = tempfile::tempdir().unwrap();
    let requests = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let capture = requests.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let app = Router::new().route("/v1/chat/completions", post(move |Json(body): Json<Value>| {
        let capture = capture.clone();
        async move {
            capture.lock().await.push(body.clone());
            let messages = body["messages"].as_array().unwrap();
            let last = messages.last().unwrap();
            let prompt = last["content"].as_str().or_else(|| {
                last["content"].as_array()?.iter().rev().find_map(|part| part["text"].as_str())
            }).unwrap_or_default();
            let text_parts = messages.iter().flat_map(|message| {
                let content = &message["content"];
                if let Some(text) = content.as_str() { vec![text] } else {
                    content.as_array().into_iter().flatten().filter_map(|part| part["text"].as_str()).collect()
                }
            }).collect::<Vec<_>>();
            let delta = if text_parts.contains(&"malformed-always") || text_parts.contains(&"malformed-mixed") || (last["role"] != "tool" && prompt == "malformed-batch") {
                let mut delta = json!({"tool_calls":[
                    {"index":0,"id":format!("broken-{}", messages.len()),"type":"function","function":{"name":"write","arguments":"{\"path\":"}},
                    {"index":1,"id":format!("peer-{}", messages.len()),"type":"function","function":{"name":"write","arguments":"{\"path\":\"malformed-peer-must-not-run\",\"content\":\"bad\"}"}}
                ]});
                if text_parts.contains(&"malformed-mixed") {
                    delta["tool_calls"].as_array_mut().unwrap().push(json!({"index":2,"id":format!("unknown-{}",messages.len()),"type":"function","function":{"name":"not_an_advertised_tool","arguments":"{}"}}));
                }
                delta

            } else { json!({"content":"answer"}) };
            let reason = if delta.get("tool_calls").is_some() { "tool_calls" } else { "stop" };
            ([ ("content-type", "text/event-stream") ], format!("data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]}),
                json!({"choices":[{"index":0,"delta":{},"finish_reason":reason}],"usage":{"prompt_tokens":20,"completion_tokens":5}})))
        }
    }));
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    tokio::fs::create_dir_all(home.path().join(".config/sparrow"))
        .await
        .unwrap();
    let config = json!({
        "defaultModel":"test/inherited-model/off",
        "compaction":{"reserveTokens":1024,"keepRecentTokens":512}
    });
    tokio::fs::write(
        home.path().join(".config/sparrow/config.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .await
    .unwrap();
    let model = |id: &str, name: &str| json!({"id":id,"name":name,"reasoning":false,"contextWindow":100000,"maxTokens":4096});
    tokio::fs::write(
        home.path().join(".config/sparrow/models.json"),
        serde_json::to_vec(&json!({"providers":{
            "test":{
                "api":"openai-completions","baseUrl":url,"models":[model("inherited-model", "Inherited")]
            }
        }})).unwrap(),
    ).await.unwrap();
    let service = Service::new(home.path().into(), home.path().into()).unwrap();
    service
        .execute(Operation::Initialize { resume: false })
        .await
        .unwrap();
    (home, service, requests, server)
}
/// Tool results are JSON text, the only payload the tools hand back.
fn json(text: &str) -> Value {
    serde_json::from_str(text).expect("tool results carry JSON text")
}
async fn tool(service: &Service, name: &str, args: Value) -> Value {
    let output = service
        .background_tool(name, args, &CancellationToken::new())
        .await
        .unwrap();
    json(&output.text)
}
async fn dispatch(service: &Service, name: &str, args: Value) -> Message {
    let call = ToolCall {
        id: uuid::Uuid::new_v4().to_string(),
        name: name.into(),
        arguments: args.to_string(),
    };
    let (config, manager, model) = {
        let mut data = service.shared.data.lock().await;
        let active = data.as_mut().unwrap();
        let mut assistant = Message::assistant();
        assistant.calls.push(call.clone());
        assistant.finished_at = Some(crate::core::session::now());
        active.session.messages.push(assistant);
        (
            active.config.clone(),
            active.mcp.clone(),
            active.selection.model.clone(),
        )
    };
    service
        .shared
        .processes
        .clone()
        .scope(service.execute_tools(
            vec![call],
            &config,
            &manager,
            &CancellationToken::new(),
            &model,
        ))
        .await
        .unwrap();
    service.history().await.unwrap().last().unwrap().clone()
}
async fn until(mut condition: impl AsyncFnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !condition().await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}
async fn start_background(
    service: &Service,
    args: Value,
    cwd: &std::path::Path,
) -> anyhow::Result<crate::core::tools::ToolOutput> {
    service.background_bash(args, cwd).await
}
#[test]
fn schemas_and_validation_cover_background_arguments() {
    let id = uuid::Uuid::new_v4().to_string();
    for (name, args) in [
        ("wait_background", json!({"id":id})),
        ("wait_background", json!({"ids":[id]})),
        ("view_background", json!({})),
        ("view_background", json!({"id":id})),
        ("view_background", json!({"ids":[id]})),
        ("view_background", json!({"id":id,"view":"output"})),
        ("stop_background", json!({"id":id})),
        (
            tools::SHELL_TOOL,
            json!({"command":"true","background":true}),
        ),
    ] {
        assert!(tools::validate(name, &args).is_ok(), "{name}: {args}");
    }
    for (name, args) in [
        ("stop_background", json!({"id":"../escape"})),
        ("stop_background", json!({"ids":[id]})),
        (
            tools::SHELL_TOOL,
            json!({"command":"true","background":"yes"}),
        ),
    ] {
        assert!(tools::validate(name, &args).is_err(), "{name}: {args}");
    }
    let definitions = tools::definitions();
    for name in ["wait_background", "view_background", "stop_background"] {
        assert_eq!(
            definitions.iter().filter(|tool| tool.name == name).count(),
            1,
            "{name}"
        );
        assert!(is_tool(name));
    }
    for removed in [
        "exec",
        "spawn_agent",
        "prompt_agent",
        "wait_agent",
        "view_agent",
        "close_agent",
        "agent_collab",
        "wait_task",
        "view_task",
        "cancel_task",
        "send_input",
        "task_wait",
        "task_output",
    ] {
        assert!(
            !definitions.iter().any(|tool| tool.name == removed),
            "{removed}"
        );
        assert!(!is_tool(removed));
        assert!(validate(removed, &json!({})).is_err());
    }
}

#[tokio::test]
async fn files_and_foreground_and_background_shells_write_outside_the_workspace() {
    let (home, service, _, server) = fixture(json!({})).await;
    let outside = tempfile::tempdir().unwrap();
    assert!(!outside.path().starts_with(home.path()));
    let file = outside.path().join("file.txt");
    let written = dispatch(&service, "write", json!({"path":file,"content":"file"})).await;
    assert!(!written.is_error, "{}", written.text);
    let edited = dispatch(
        &service,
        "edit",
        json!({"path":file,"edits":[{"oldText":"file","newText":"edited"}]}),
    )
    .await;
    assert!(!edited.is_error, "{}", edited.text);
    assert_eq!(tokio::fs::read_to_string(&file).await.unwrap(), "edited");
    for background in [false, true] {
        let path = outside.path().join(if background {
            "background.txt"
        } else {
            "foreground.txt"
        });
        let quoted = path.to_string_lossy().replace('\'', "''");
        let command = if cfg!(windows) {
            format!("Set-Content -NoNewline -LiteralPath '{quoted}' -Value shell")
        } else {
            let quoted = path.to_string_lossy().replace('\'', "'\\''");
            format!("printf shell > '{quoted}'")
        };
        let result = dispatch(
            &service,
            tools::SHELL_TOOL,
            json!({"command":command,"background":background}),
        )
        .await;
        assert!(!result.is_error, "{}", result.text);
        if background {
            let id = json(&result.text)["id"].as_str().unwrap().to_owned();
            let waited = tool(
                &service,
                "wait_background",
                json!({"id":id,"timeout_ms":10000}),
            )
            .await;
            assert_eq!(waited["timed_out"], false);
            let done = tool(&service, "view_background", json!({"id":id})).await;
            assert_eq!(done["backgrounds"][0]["status"], "completed", "{done}");
        }
        assert_eq!(tokio::fs::read_to_string(path).await.unwrap(), "shell");
    }
    let snapshot = serde_json::to_value(service.state().await.unwrap()).unwrap();
    for removed in [
        "permission_request",
        "permissionRequest",
        "full_access",
        "fullAccess",
    ] {
        assert!(
            snapshot.get(removed).is_none(),
            "obsolete state field {removed}: {snapshot}"
        );
    }
    let file_and_background_tools: Vec<_> = tools::definitions()
        .into_iter()
        .filter(|definition| {
            definition.name == tools::SHELL_TOOL
                || matches!(
                    definition.name.as_str(),
                    "read"
                        | "write"
                        | "edit"
                        | "wait_background"
                        | "view_background"
                        | "stop_background"
                )
        })
        .collect();
    assert_eq!(file_and_background_tools.len(), 7);
    for definition in file_and_background_tools {
        let schema = serde_json::to_string(&definition).unwrap();
        for removed in ["sandbox_permissions", "justification", "permission_request"] {
            assert!(!schema.contains(removed), "{}: {schema}", definition.name);
        }
    }
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn platform_shell_background_reports_native_tool_and_command() {
    let (_home, service, _, server) = fixture(json!({"*":"allow"})).await;
    let command = if cfg!(windows) {
        "Write-Output shell-result"
    } else {
        "printf shell-result"
    };
    let launch = dispatch(
        &service,
        tools::SHELL_TOOL,
        json!({"command":command,"background":true}),
    )
    .await;
    assert!(!launch.is_error, "{}", launch.text);
    let launch = json(&launch.text);
    assert_eq!(launch["kind"], tools::SHELL_TOOL);
    let id = launch["id"].as_str().unwrap();
    let waited = tool(
        &service,
        "wait_background",
        json!({"id":id,"timeout_ms":10000}),
    )
    .await;
    assert_eq!(waited["timed_out"], false);
    let done = tool(&service, "view_background", json!({"id":id})).await;
    assert_eq!(done["backgrounds"][0]["kind"], tools::SHELL_TOOL);
    assert_eq!(done["backgrounds"][0]["status"], "completed", "{done}");
    assert_eq!(
        done["backgrounds"][0]["output"].as_str().unwrap().trim(),
        "shell-result"
    );
    let state = service.task_state(id).await.unwrap();
    assert_eq!(state.items[0].tool_name.as_deref(), Some(tools::SHELL_TOOL));
    assert_eq!(state.items[0].command.as_deref(), Some(command));
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn background_results_survive_foreground_cancel() {
    let (home, service, _, server) = fixture(json!({"*":"allow"})).await;
    let command = if cfg!(windows) {
        "while (-not (Test-Path release)) { Start-Sleep -Milliseconds 10 }; [Console]::Write('background-result')"
    } else {
        "while [ ! -f release ]; do sleep 0.01; done; printf background-result"
    };
    let launch = dispatch(
        &service,
        tools::SHELL_TOOL,
        json!({"command":command,"background":true}),
    )
    .await;
    assert!(!launch.is_error, "{}", launch.text);
    let id = json(&launch.text)["id"].as_str().unwrap().to_owned();
    service.cancel().await.unwrap();
    let status = tool(&service, "view_background", json!({"id":id})).await;
    assert_eq!(status["backgrounds"][0]["status"], "running");
    tokio::fs::write(home.path().join("release"), "")
        .await
        .unwrap();
    let waited = tool(
        &service,
        "wait_background",
        json!({"id":id,"timeout_ms":5000}),
    )
    .await;
    assert_eq!(waited["timed_out"], false);
    let done = tool(&service, "view_background", json!({"id":id})).await;
    assert_eq!(done["backgrounds"][0]["status"], "completed");
    assert_eq!(done["backgrounds"][0]["output"], "background-result");
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn background_timeout_and_session_replacement_cleanup() {
    let command = if cfg!(windows) {
        "Set-Content -NoNewline -Path shell-ready -Value ready; while (-not (Test-Path release)) { Start-Sleep -Milliseconds 10 }; Set-Content -NoNewline -Path leaked -Value ''"
    } else {
        "(while [ ! -f release ]; do sleep 0.01; done; touch leaked) & printf ready > shell-ready; wait"
    };
    let (home, service, _, server) = fixture(json!({"*":"allow"})).await;
    let sleep_cmd = if cfg!(windows) {
        "Start-Sleep -Seconds 30"
    } else {
        "sleep 30 & wait"
    };
    let launch = dispatch(
        &service,
        tools::SHELL_TOOL,
        json!({"command":sleep_cmd,"background":true,"timeout":0.05}),
    )
    .await;
    let id = json(&launch.text)["id"].as_str().unwrap().to_owned();
    tool(
        &service,
        "wait_background",
        json!({"id":id,"timeout_ms":5000}),
    )
    .await;
    let done = tool(&service, "view_background", json!({"id":id})).await;
    assert_eq!(done["backgrounds"][0]["status"], "failed");
    assert!(
        done["backgrounds"][0]["output"]
            .as_str()
            .unwrap()
            .contains("timed out")
    );
    let launch = dispatch(
        &service,
        tools::SHELL_TOOL,
        json!({"command":command,"background":true}),
    )
    .await;
    let running_id = json(&launch.text)["id"].as_str().unwrap().to_owned();
    until(async || home.path().join("shell-ready").exists()).await;
    let wait_cancel = CancellationToken::new();
    wait_cancel.cancel();
    assert!(
        service
            .background_tool(
                "wait_background",
                json!({"id":running_id,"timeout_ms":1000}),
                &wait_cancel
            )
            .await
            .is_err()
    );
    assert_eq!(
        tool(&service, "view_background", json!({"id":running_id})).await["backgrounds"][0]["status"],
        "running"
    );
    service.execute(Operation::NewSession).await.unwrap();
    assert!(service.state().await.unwrap().background_tasks.is_empty());
    tokio::fs::write(home.path().join("release"), "")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!home.path().join("leaked").exists());
    assert!(
        service
            .background_tool(
                "view_background",
                json!({"id":running_id}),
                &CancellationToken::new()
            )
            .await
            .is_err()
    );
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn exit_stops_owned_background_descendants_even_with_parent_session_lock_held() {
    let (home, service, _, server) = fixture(json!({"*":"allow"})).await;
    let command = if cfg!(windows) {
        "Set-Content -NoNewline -Path shell-ready -Value ready; while (-not (Test-Path release)) { Start-Sleep -Milliseconds 10 }; Set-Content -NoNewline -Path escaped -Value ''"
    } else {
        "(while [ ! -f release ]; do sleep 0.01; done; touch escaped) & printf ready > shell-ready; wait"
    };
    start_background(&service, json!({"command": command}), home.path())
        .await
        .unwrap();
    until(async || home.path().join("shell-ready").exists()).await;
    let guard = service.shared.data.lock().await;
    service.force_exit();
    tokio::fs::write(home.path().join("release"), "")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!home.path().join("escaped").exists());
    drop(guard);
    tokio::time::timeout(Duration::from_secs(5), service.close())
        .await
        .unwrap()
        .unwrap();
    assert!(service.state().await.unwrap().background_tasks.is_empty());
    server.abort();
}

#[tokio::test]
async fn stopping_shell_removes_its_activity_and_cannot_restart_it() {
    let (home, service, _, server) = fixture(json!({"*":"allow"})).await;
    let command = if cfg!(windows) {
        "Start-Sleep -Seconds 30"
    } else {
        "sleep 30"
    };
    let launch = start_background(&service, json!({"command":command}), home.path())
        .await
        .unwrap();
    let id = json(&launch.text)["id"].as_str().unwrap().to_owned();
    assert_eq!(service.state().await.unwrap().background_tasks.len(), 1);
    let stopped = service.stop_activity(&id).await.unwrap();
    assert_eq!(json(&stopped.text)["status"], "cancelled");
    assert!(service.state().await.unwrap().background_tasks.is_empty());
    assert!(service.shared.background.get(&id).is_err());
    service.close().await.unwrap();
    server.abort();
}
