use super::*;
use crate::{
    core::{
        Operation,
        session::{Message, Store, ToolCall},
    },
    protocol::PermissionDecision,
};
use axum::{Json, Router, routing::post};

mod output_tests;

mod batch_close_tests;

mod failure_wait_tests;
mod wait_agent_tests;

mod optimization_tests;

mod collaboration_tests;

/// Legacy fixture steering: rules no longer reach config. A mutator whose
/// surface asks instead requests explicit one-call escalation, preserving
/// approval-wait coverage without inventing a policy engine.
fn fixture_surface_asks(rule: &Value) -> bool {
    match rule {
        Value::String(action) => action == "ask",
        Value::Object(entries) => entries.values().any(fixture_surface_asks),
        _ => false,
    }
}

fn fixture_escalates(steering: &Value, tool: &str) -> bool {
    // Avoid a cfg-dependent duplicate pattern: SHELL_TOOL is "bash" on Unix
    // and "pwsh" on Windows.
    if !matches!(tool, "write" | "edit" | "bash" | "pwsh") && tool != tools::SHELL_TOOL {
        return false;
    }
    steering
        .get(tool)
        .or_else(|| steering.get("*"))
        .is_some_and(fixture_surface_asks)
}

fn escalate_fixture_tool_calls(delta: &mut Value, steering: &Value) {
    let Some(calls) = delta["tool_calls"].as_array_mut() else {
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
        object.insert(
            "justification".into(),
            json!("fixture requests one-call escalation"),
        );
        call["function"]["arguments"] = json!(args.to_string());
    }
}

async fn fixture(
    steering: Value,
) -> (
    tempfile::TempDir,
    Service,
    Arc<tokio::sync::Mutex<Vec<Value>>>,
    tokio::task::JoinHandle<()>,
) {
    fixture_with_config(steering, json!({})).await
}

async fn fixture_with_config(
    steering: Value,
    overrides: Value,
) -> (
    tempfile::TempDir,
    Service,
    Arc<tokio::sync::Mutex<Vec<Value>>>,
    tokio::task::JoinHandle<()>,
) {
    let home = tempfile::tempdir().unwrap();
    let requests = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let capture = requests.clone();
    let steering = Arc::new(steering);
    let mock_steering = steering.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let app = Router::new().route("/v1/chat/completions", post(move |Json(body): Json<Value>| {
        let capture = capture.clone();
        let steering = mock_steering.clone();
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
            let auto_submit = text_parts.contains(&"AUTO_SUBMIT_WORKER");
            let already_submitted = messages.iter().any(|message| message["role"] == "tool" && message["tool_call_id"] == "auto-submit");
            let review_notice = text_parts.iter().find(|text| text.contains("[Sparrow runtime context: pending task review]"));
            let review_parent = text_parts.contains(&"review-submissions");
            let mut delta = if review_parent && let Some(notice) = review_notice {
                let task_id = notice.split("Notice: Task ").nth(1).unwrap().split_whitespace().next().unwrap();
                if let Some(inspected) = messages.iter().rev().find(|message| message["role"] == "tool" && message["tool_call_id"] == "review-get-task") {
                    let task: Value = serde_json::from_str(inspected["content"].as_str().unwrap()).unwrap();
                    json!({"tool_calls":[{"index":0,"id":"review-accept","type":"function","function":{
                        "name":"agent_collab","arguments":json!({"action":"accept","task_id":task_id,"expected_revision":task["revision"],"task_revision":task["task"]["revision"],"brief_revision":task["brief_revision"],"reason":"Verified the fixture evidence"}).to_string()
                    }}]})
                } else {
                    json!({"tool_calls":[{"index":0,"id":"review-get-task","type":"function","function":{
                        "name":"agent_collab","arguments":json!({"action":"get_task","task_id":task_id}).to_string()
                    }}]})
                }
            } else if auto_submit && !already_submitted {
                let context = text_parts.iter().rev().find_map(|content| {
                    content.starts_with("[Sparrow collaboration context;")
                        .then(|| serde_json::from_str::<Value>(content.split_once('\n').unwrap().1).unwrap())
                }).expect("bound worker receives durable context");
                let arguments = json!({"action":"update","task_id":context["task"]["id"],"attempt_id":context["task"]["attempt_id"],"task_revision":context["task"]["revision"],"brief_revision":context["brief_revision"],"status":"submitted","summary":"MODEL_SUBMITTED_RESULT","evidence":["src/core/model.rs:29"]}).to_string();
                json!({"tool_calls":[
                    {"index":0,"id":"auto-submit","type":"function","function":{"name":"agent_collab","arguments":arguments}},
                    {"index":1,"id":"late-write","type":"function","function":{"name":"write","arguments":"{\"path\":\"auto-should-not-exist\",\"content\":\"bad\"}"}}
                ]})
            } else if text_parts.contains(&"malformed-always") || text_parts.contains(&"malformed-mixed") || (last["role"] != "tool" && prompt == "malformed-batch") {
                let mut delta = json!({"tool_calls":[
                    {"index":0,"id":format!("broken-{}", messages.len()),"type":"function","function":{"name":"write","arguments":"{\"path\":"}},
                    {"index":1,"id":format!("peer-{}", messages.len()),"type":"function","function":{"name":"write","arguments":"{\"path\":\"malformed-peer-must-not-run\",\"content\":\"bad\"}"}}
                ]});
                if text_parts.contains(&"malformed-mixed") {
                    delta["tool_calls"].as_array_mut().unwrap().push(json!({"index":2,"id":format!("unknown-{}",messages.len()),"type":"function","function":{"name":"not_an_advertised_tool","arguments":"{}"}}));
                }
                delta
            } else if text_parts.contains(&"many-reads") && messages.iter().filter(|message| message["role"] == "tool").count() < 129 {
                let completed = messages.iter().filter(|message| message["role"] == "tool").count();
                let end = if completed == 0 { 64 } else { 129 };
                let calls = (completed..end).enumerate().map(|(index, call)| json!({
                    "index":index,"id":format!("read-{call}"),"type":"function",
                    "function":{"name":"read","arguments":json!({"path":"read-target.txt"}).to_string()}
                })).collect::<Vec<_>>();
                json!({"tool_calls":calls})
            } else if last["role"] != "tool" && prompt == "write-file" {
                json!({"tool_calls":[{"index":0,"id":"child-write","type":"function","function":{"name":"write","arguments":"{\"path\":\"child.txt\",\"content\":\"child output\"}"}}]})
            } else if last["role"] != "tool" && prompt == "hold" {
                let (command, tool_name) = if cfg!(windows) {
                    (
                        "Set-Content -NoNewline -Path agent-ready -Value ready; Start-Sleep -Seconds 30",
                        tools::SHELL_TOOL,
                    )
                } else {
                    (
                        "sleep 30 & printf ready > agent-ready; wait",
                        tools::SHELL_TOOL,
                    )
                };
                let arguments = json!({"command": command}).to_string();
                json!({"tool_calls":[{"index":0,"id":"child-hold","type":"function","function":{"name":tool_name,"arguments":arguments}}]})
            } else if prompt == "long-answer" {
                json!({"content":long_answer()})
            } else { json!({"content":"child answer"}) };
            escalate_fixture_tool_calls(&mut delta, &steering);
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
    let mut config = json!({
        "defaultModel":"test/inherited-model/off",
        "compaction":{"reserveTokens":1024,"keepRecentTokens":512}
    });
    config
        .as_object_mut()
        .unwrap()
        .extend(overrides.as_object().unwrap().clone());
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
                "api":"openai-completions","baseUrl":url,"models":[
                    model("inherited-model", "Inherited"),
                    model("selected-model", "Selected"),
                    model("subagent-model", "Subagent"),
                    model("ambiguous-model", "Ambiguous")
                ]
            },
            "other":{
                "api":"openai-completions","baseUrl":url,"models":[
                    model("other-model", "Other"),
                    model("ambiguous-model", "Other ambiguous")
                ]
            }
        }}))
        .unwrap(),
    )
    .await
    .unwrap();
    let service = Service::new(home.path().into(), home.path().into()).unwrap();
    service
        .execute(Operation::Initialize { resume: false })
        .await
        .unwrap();
    {
        let mut data = service.shared.data.lock().await;
        let active = data.as_mut().unwrap();
        active
            .session
            .sync_instructions("inherited instructions".into());
        active
            .session
            .messages
            .push(Message::user("private-parent-context".into()));
        active.store.save(&active.session).await.unwrap();
    }
    (home, service, requests, server)
}
fn long_answer() -> String {
    // Multibyte characters, control characters and JSON escapes expose both
    // byte/character pagination bugs and output-budget expansion bugs.
    "研究报告\n\"quoted\"\\\t\u{1}".repeat(6000)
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
/// Dispatch one explicitly escalated call and answer its approval prompt.
async fn dispatch_escalated(
    service: &Service,
    name: &str,
    args: Value,
    decision: PermissionDecision,
) -> Message {
    let launched = {
        let service = service.clone();
        let name = name.to_owned();
        tokio::spawn(async move { dispatch(&service, &name, args).await })
    };
    until(async || service.state().await.unwrap().permission_request.is_some()).await;
    let request = service.state().await.unwrap().permission_request.unwrap();
    assert_eq!(request.tool, name);
    service
        .execute(Operation::RespondPermission {
            id: request.id,
            decision,
            reason: None,
        })
        .await
        .unwrap();
    launched.await.unwrap()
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
/// Direct launches from tests must enter the same sandbox scope as tool calls.
async fn start_background(
    service: &Service,
    args: Value,
    cwd: &std::path::Path,
) -> anyhow::Result<crate::core::tools::ToolOutput> {
    let sandbox = {
        let data = service.shared.data.lock().await;
        data.as_ref().unwrap().permissions.sandbox.clone()
    };
    crate::core::sandbox::scope(sandbox, false, service.background_bash(args, cwd)).await
}

#[test]
fn schemas_and_validation_cover_background_and_agent_arguments() {
    let valid_id = uuid::Uuid::new_v4().to_string();
    for (name, args) in [
        ("spawn_agent", json!({"message":"task"})),
        (
            "spawn_agent",
            json!({"message":"task","tools":[],"writable_paths":[],"mcp_servers":[]}),
        ),
        (
            "spawn_agent",
            json!({"message":"task","tools":["read","edit"],"writable_paths":["src"],"mcp_servers":["docs"]}),
        ),
        ("prompt_agent", json!({"id":valid_id,"message":"task"})),
        ("wait_agent", json!({"ids":[valid_id.clone()]})),
        ("view_agent", json!({})),
        ("view_agent", json!({"id":valid_id.clone()})),
        ("view_agent", json!({"ids":[valid_id.clone()]})),
        ("view_agent", json!({"id":valid_id.clone(),"view":"reply"})),
        (
            "view_agent",
            json!({"id":valid_id.clone(),"view":"transcript"}),
        ),
        ("close_agent", json!({"id":valid_id.clone()})),
        ("close_agent", json!({"ids":[valid_id.clone()]})),
        (
            "close_agent",
            json!({"ids":[valid_id.clone(), uuid::Uuid::new_v4().to_string()]}),
        ),
        ("wait_background", json!({"id":valid_id.clone()})),
        ("wait_background", json!({"ids":[valid_id.clone()]})),
        ("view_background", json!({})),
        ("view_background", json!({"id":valid_id.clone()})),
        ("view_background", json!({"ids":[valid_id.clone()]})),
        (
            "view_background",
            json!({"id":valid_id.clone(),"view":"output"}),
        ),
        ("stop_background", json!({"id":valid_id.clone()})),
        (
            tools::SHELL_TOOL,
            json!({"command":"true","background":true}),
        ),
    ] {
        assert!(tools::validate(name, &args).is_ok(), "{name}: {args}");
    }
    for (name, args) in [
        ("spawn_agent", json!({"message":" "})),
        ("spawn_agent", json!({"message":"task","unknown":true})),
        ("spawn_agent", json!({"message":"task","tools":"read"})),
        ("spawn_agent", json!({"message":"task","tools":[""]})),
        (
            "spawn_agent",
            json!({"message":"task","writable_paths":[" "]}),
        ),
        ("spawn_agent", json!({"message":"task","mcp_servers":[1]})),
        (
            "spawn_agent",
            json!({"message":"task","mcp_servers":["bad\nname"]}),
        ),
        (
            "spawn_agent",
            json!({"message":"task","writable_paths":vec!["a"; 257]}),
        ),
        ("prompt_agent", json!({"id":"not-an-id","message":"task"})),
        ("prompt_agent", json!({"id":valid_id,"message":" "})),
        ("send_input", json!({"id":valid_id,"message":"task"})),
        ("wait_agent", json!({"ids":[]})),
        ("wait_agent", json!({"id":valid_id.clone()})),
        ("wait_agent", json!({"ids":vec![valid_id.clone(); 7]})),
        (
            "wait_agent",
            json!({"ids":[valid_id.clone()],"timeout_ms":86400001}),
        ),
        ("close_agent", json!({"id":"not-an-id"})),
        ("wait_background", json!({})),
        (
            "wait_background",
            json!({"id":valid_id.clone(),"ids":[valid_id.clone()]}),
        ),
        ("wait_background", json!({"ids":[]})),
        ("wait_background", json!({"ids":vec![valid_id.clone(); 65]})),
        ("wait_background", json!({"id":"not-an-id"})),
        (
            "wait_background",
            json!({"id":valid_id.clone(),"timeout_ms":86400001}),
        ),
        ("stop_background", json!({"id":"../escape"})),
        ("view_agent", json!({"wait_ms":1})),
        ("view_agent", json!({"until_done":true})),
        ("view_agent", json!({"timeout_ms":1})),
        ("view_agent", json!({"mode":"all"})),
        (
            "view_agent",
            json!({"id":valid_id.clone(),"ids":[valid_id.clone()]}),
        ),
        ("view_agent", json!({"ids":[]})),
        ("view_agent", json!({"view":"output"})),
        (
            "view_agent",
            json!({"ids":[valid_id.clone()],"view":"reply"}),
        ),
        ("view_agent", json!({"id":valid_id.clone(),"limit":0})),
        ("view_agent", json!({"id":valid_id.clone(),"limit":4097})),
        ("view_background", json!({"wait_ms":1})),
        ("view_background", json!({"until_done":true})),
        ("view_background", json!({"timeout_ms":1})),
        ("view_background", json!({"mode":"all"})),
        (
            "view_background",
            json!({"id":valid_id.clone(),"ids":[valid_id.clone()]}),
        ),
        ("view_background", json!({"ids":[]})),
        ("view_background", json!({"view":"reply"})),
        ("view_background", json!({"view":"transcript"})),
        (
            "view_background",
            json!({"ids":[valid_id.clone()],"view":"output"}),
        ),
        ("view_background", json!({"id":valid_id.clone(),"limit":0})),
        (
            "view_background",
            json!({"id":valid_id.clone(),"limit":4097}),
        ),
        ("wait_task", json!({"id":valid_id})),
        ("view_task", json!({})),
        ("cancel_task", json!({"id":valid_id})),
        ("task_wait", json!({"id":valid_id})),
        ("task_output", json!({})),
        (
            tools::SHELL_TOOL,
            json!({"command":"true","background":"yes"}),
        ),
    ] {
        assert!(tools::validate(name, &args).is_err(), "{name}: {args}");
    }
    let tools = tools::definitions();
    for name in [
        "spawn_agent",
        "prompt_agent",
        "wait_agent",
        "view_agent",
        "close_agent",
        "wait_background",
        "view_background",
        "stop_background",
    ] {
        assert_eq!(
            tools.iter().filter(|tool| tool.name == name).count(),
            1,
            "{name}"
        );
        assert!(is_tool(name));
    }
    for rejected in [
        "wait_task",
        "view_task",
        "cancel_task",
        "send_input",
        "task_wait",
        "task_output",
    ] {
        assert_eq!(
            tools.iter().filter(|tool| tool.name == rejected).count(),
            0,
            "{rejected}"
        );
        assert!(!is_tool(rejected));
    }
}

#[test]
fn spawn_description_limits_delegation_and_review_to_substantial_work() {
    let declarations = tools::definitions();
    let spawn = declarations
        .iter()
        .find(|tool| tool.name == "spawn_agent")
        .unwrap();
    for requirement in [
        "Default to doing the work yourself",
        "independent review, independent research/context isolation",
        "handoff, validation, integration and rework costs",
        "even without parallelism",
        "Do not assume a worker is as capable as the parent",
        "Handle small local changes and known-cause fixes directly",
        "no routine subagent review unless explicitly requested",
        "Keep the main work with the parent",
        "never use subagents when prohibited by the user",
        "the parent owns synthesis, integration, conflict resolution and final validation",
    ] {
        assert!(
            spawn.description.contains(requirement),
            "Missing guideline: {requirement}"
        );
    }
    assert!(
        !spawn
            .description
            .contains("prefer parallel read-only exploration")
    );
}

#[tokio::test]
async fn dynamic_scope_filters_requests_enforces_writes_and_survives_followups() {
    let (home, service, requests, server) = fixture(json!({"*":"allow"})).await;
    let result = dispatch(
        &service,
        "spawn_agent",
        json!({
            "message":"answer", "tools":["read","write","edit"],
            "writable_paths":["allowed"], "mcp_servers":[]
        }),
    )
    .await;
    assert!(!result.is_error, "{}", result.text);
    let id = json(&result.text)["id"].as_str().unwrap().to_owned();
    tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"timeout_ms":5000}),
    )
    .await;
    let task = service.shared.background.get(&id).unwrap();
    let Kind::Agent(child) = &task.kind else {
        panic!("expected agent")
    };
    let names = requests.lock().await[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(names, ["read", "write", "edit"]);
    let allowed = dispatch(
        child,
        "write",
        json!({"path":"allowed/new.txt","content":"before"}),
    )
    .await;
    assert!(!allowed.is_error, "{}", allowed.text);
    let edited = dispatch(
        child,
        "edit",
        json!({"path":"allowed/new.txt","edits":[{"oldText":"before","newText":"after"}]}),
    )
    .await;
    assert!(!edited.is_error, "{}", edited.text);
    assert_eq!(
        tokio::fs::read_to_string(home.path().join("allowed/new.txt"))
            .await
            .unwrap(),
        "after"
    );
    for (name, args) in [
        ("write", json!({"path":"outside.txt","content":"bad"})),
        (
            "write",
            json!({"path":"allowed/../escape.txt","content":"bad"}),
        ),
        (
            "edit",
            json!({"path":"outside.txt","edits":[{"oldText":"x","newText":"bad"}]}),
        ),
        (
            tools::SHELL_TOOL,
            json!({"command": if cfg!(windows) { "Set-Content -NoNewline -Path shell-escape -Value ''" } else { "touch shell-escape" }, "background": true}),
        ),
        ("mcp", json!({})),
    ] {
        let rejected = dispatch(child, name, args).await;
        assert!(rejected.is_error, "{name}: {}", rejected.text);
        assert!(
            rejected.text.contains("scope") || rejected.text.contains("writable paths"),
            "{}",
            rejected.text
        );
    }
    assert!(!home.path().join("outside.txt").exists());
    assert!(!home.path().join("escape.txt").exists());
    assert!(!home.path().join("shell-escape").exists());
    let parent_write = dispatch(
        &service,
        "write",
        json!({"path":"parent.txt","content":"parent still unrestricted"}),
    )
    .await;
    assert!(!parent_write.is_error, "{}", parent_write.text);
    tool(
        &service,
        "prompt_agent",
        json!({"id":id,"message":"write-file"}),
    )
    .await;
    tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"timeout_ms":5000}),
    )
    .await;
    assert!(!home.path().join("child.txt").exists());
    assert!(
        child
            .history()
            .await
            .unwrap()
            .iter()
            .any(|message| message.is_error && message.text.contains("writable paths"))
    );
    for body in requests.lock().await.iter() {
        assert!(
            !body["tools"]
                .to_string()
                .contains(&format!("\"{}\"", tools::SHELL_TOOL))
        );
        assert!(!body["tools"].to_string().contains("\"mcp\""));
    }
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn empty_tool_scope_and_invalid_tool_names_are_handled_explicitly() {
    let (_home, service, requests, server) = fixture(json!({"*":"allow"})).await;
    for args in [
        json!({"message":"answer","tools":["typo"]}),
        json!({"message":"answer","tools":["spawn_agent"]}),
        json!({"message":"answer","mcp_servers":["unknown"]}),
    ] {
        assert!(dispatch(&service, "spawn_agent", args).await.is_error);
    }
    assert!(service.shared.background.0.lock().unwrap().is_empty());
    let result = dispatch(
        &service,
        "spawn_agent",
        json!({"message":"answer","tools":[]}),
    )
    .await;
    assert!(!result.is_error, "{}", result.text);
    let id = json(&result.text)["id"].as_str().unwrap().to_owned();
    tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"timeout_ms":5000}),
    )
    .await;
    let bodies = requests.lock().await;
    assert_eq!(bodies.len(), 1);
    assert!(
        bodies[0]["tools"].is_null() || bodies[0]["tools"].as_array().is_some_and(Vec::is_empty)
    );
    drop(bodies);
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn task_ceilings_cannot_be_widened_by_explicit_escalation() {
    let (home, service, _requests, server) = fixture(json!({"*":"allow"})).await;
    tokio::fs::create_dir(home.path().join("allowed"))
        .await
        .unwrap();
    let result = dispatch(
        &service,
        "spawn_agent",
        json!({
            "message":"answer", "tools":["write"], "writable_paths":["allowed"]
        }),
    )
    .await;
    assert!(!result.is_error, "{}", result.text);
    let id = json(&result.text)["id"].as_str().unwrap().to_owned();
    tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"timeout_ms":5000}),
    )
    .await;
    let task = service.shared.background.get(&id).unwrap();
    let Kind::Agent(child) = &task.kind else {
        panic!("expected agent")
    };
    // Escalation needs an approval, but it must never widen the task ceiling.
    let rejected = dispatch(
        child,
        "write",
        json!({
            "path":"denied.txt","content":"bad",
            "sandbox_permissions":"danger-full-access",
            "justification":"approval cannot widen a task ceiling"
        }),
    )
    .await;
    assert!(rejected.is_error, "{}", rejected.text);
    assert!(
        rejected.text.contains("writable paths"),
        "{}",
        rejected.text
    );
    assert!(service.state().await.unwrap().permission_request.is_none());
    assert!(!home.path().join("denied.txt").exists());
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn subagent_mcp_scope_hides_other_servers_and_denies_gateway_targets() {
    let (home, service, requests, server) = fixture(json!({"*":"allow"})).await;
    tokio::fs::write(home.path().join(".config/sparrow/mcp.json"), serde_json::to_vec(&json!({
        "mcpServers":{
            "allowed":{"url":"http://127.0.0.1:1/mcp","description":"allowed-server-description"},
            "blocked":{"url":"http://127.0.0.1:1/mcp","description":"blocked-server-description"}
        }
    })).unwrap()).await.unwrap();
    service.call("agent.reload", json!({})).await.unwrap();
    let result = dispatch(
        &service,
        "spawn_agent",
        json!({"message":"answer","tools":["mcp"],"mcp_servers":["allowed"]}),
    )
    .await;
    assert!(!result.is_error, "{}", result.text);
    let id = json(&result.text)["id"].as_str().unwrap().to_owned();
    tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"timeout_ms":5000}),
    )
    .await;
    let task = service.shared.background.get(&id).unwrap();
    let Kind::Agent(child) = &task.kind else {
        panic!("expected agent")
    };
    let bodies = requests.lock().await;
    assert!(bodies[0].to_string().contains("allowed-server-description"));
    assert!(!bodies[0].to_string().contains("blocked-server-description"));
    drop(bodies);
    let status = dispatch(child, "mcp", json!({})).await;
    assert!(!status.is_error, "{}", status.text);
    let states: Value = serde_json::from_str(&status.text).unwrap();
    assert_eq!(states.as_array().unwrap().len(), 1);
    assert_eq!(states[0]["name"], "allowed");
    for args in [
        json!({"server":"blocked"}),
        json!({"connect":"blocked"}),
        json!({"search":"anything","server":"blocked"}),
        json!({"describe":"blocked:tool"}),
        json!({"tool":"blocked:tool","args":{}}),
    ] {
        let rejected = dispatch(child, "mcp", args).await;
        assert!(rejected.is_error, "{}", rejected.text);
        assert!(
            rejected.text.contains("Unknown MCP server"),
            "{}",
            rejected.text
        );
    }
    assert_eq!(
        service
            .shared
            .data
            .lock()
            .await
            .as_ref()
            .unwrap()
            .mcp
            .prompt_catalog()
            .len(),
        2
    );
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn subagent_inherits_environment_not_history_and_keeps_parent_latest_pointer() {
    let (home, service, requests, server) = fixture(json!({"*":"allow"})).await;
    let parent_id = service.state().await.unwrap().session_id;
    let result = dispatch(&service, "spawn_agent", json!({"message":"answer"})).await;
    assert!(!result.is_error, "{}", result.text);
    let id = json(&result.text)["id"].as_str().unwrap().to_owned();
    let completed = tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"timeout_ms":5000}),
    )
    .await;
    assert_eq!(completed["agents"][0]["status"], "completed");
    assert_eq!(completed["agents"][0]["output"], "child answer");
    let bodies = requests.lock().await;
    assert_eq!(bodies.len(), 1);
    assert_eq!(bodies[0]["model"], "inherited-model");
    assert!(bodies[0].to_string().contains("inherited instructions"));
    assert!(!bodies[0].to_string().contains("private-parent-context"));
    assert!(
        !bodies[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["function"]["name"] == "spawn_agent")
    );
    drop(bodies);
    let store = Store::new(home.path(), home.path());
    assert_eq!(store.load(None).await.unwrap().unwrap().id, parent_id);
    assert_eq!(store.list().await.unwrap().len(), 1);
    let saved = store
        .for_subagent(&parent_id)
        .load(Some(&id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.parent_session_id.as_deref(), Some(parent_id.as_str()));
    assert_eq!(saved.messages[0].text, "answer");
    assert!(
        !service
            .history()
            .await
            .unwrap()
            .iter()
            .any(|message| message.text == "child answer")
    );
    tool(
        &service,
        "prompt_agent",
        json!({"id":id,"message":"follow up"}),
    )
    .await;
    tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"timeout_ms":5000}),
    )
    .await;
    let requests = requests.lock().await;
    assert_eq!(requests.len(), 2);
    assert!(requests[1].to_string().contains("child answer"));
    assert!(requests[1].to_string().contains("follow up"));
    assert!(requests[1].to_string().contains("answer"));
    drop(requests);
    let closed = tool(&service, "close_agent", json!({"id":id})).await;
    assert_eq!(closed["status"], "closed");
    assert_eq!(closed["last_turn_status"], "completed");
    let state = service.state().await.unwrap();
    assert_eq!(state.background_tasks.len(), 1);
    assert_eq!(state.background_tasks[0].id, id);
    assert_eq!(state.background_tasks[0].status, "closed");
    service.close().await.unwrap();
    server.abort();
}

async fn spawn_and_wait(service: &Service, args: Value) -> String {
    let launch = dispatch(service, "spawn_agent", args).await;
    assert!(!launch.is_error, "{}", launch.text);
    let id = json(&launch.text)["id"].as_str().unwrap().to_owned();
    let done = tool(service, "wait_agent", json!({"ids":[id],"timeout_ms":5000})).await;
    assert_eq!(done["agents"][0]["status"], "completed", "{done}");
    id
}

async fn enable_test_model_reasoning(home: &Path) {
    let path = home.join(".config/sparrow/models.json");
    let mut models: Value = serde_json::from_slice(&tokio::fs::read(&path).await.unwrap()).unwrap();
    for model in models["providers"]["test"]["models"]
        .as_array_mut()
        .unwrap()
    {
        model["reasoning"] = json!(true);
    }
    tokio::fs::write(path, serde_json::to_vec(&models).unwrap())
        .await
        .unwrap();
}

#[tokio::test]
async fn configured_subagent_model_is_sent_for_general_and_model_less_profiles() {
    for (reference, expected, expected_name) in [
        ("test/subagent-model", "subagent-model", "Subagent"),
        ("test/subagent-model/off", "subagent-model", "Subagent"),
        ("other/other-model", "other-model", "Other"),
        // Qualified references remain valid even when the bare ID is ambiguous.
        (
            "other/ambiguous-model",
            "ambiguous-model",
            "Other ambiguous",
        ),
    ] {
        let (home, service, requests, server) = fixture_with_config(
            json!({"*":"allow"}),
            json!({"defaultSubagentModel":reference}),
        )
        .await;
        enable_test_model_reasoning(home.path()).await;
        let directory = home.path().join(".config/sparrow/agents");
        tokio::fs::create_dir_all(&directory).await.unwrap();
        tokio::fs::write(
            directory.join("helper.md"),
            "---\nname: helper\ndescription: Help with tasks\n---\nUse the configured default model.",
        )
        .await
        .unwrap();
        service.execute(Operation::Reload).await.unwrap();
        service
            .execute(Operation::SetModel("test/selected-model".into()))
            .await
            .unwrap();
        service
            .execute(Operation::SetThinking("high".into()))
            .await
            .unwrap();
        let parent = service.state().await.unwrap();
        let mut ids = Vec::new();
        for args in [
            json!({"message":"answer"}),
            json!({"message":"answer","agent_type":"general"}),
            json!({"message":"answer","agent_type":"helper"}),
        ] {
            let id = spawn_and_wait(&service, args).await;
            assert_eq!(
                service.task_state(&id).await.unwrap().model_name,
                expected_name,
                "{reference}"
            );
            ids.push(id);
        }
        {
            let bodies = requests.lock().await;
            assert_eq!(bodies.len(), 3, "{reference}");
            for (body, effort) in bodies.iter().zip(["none", "none", "high"]) {
                assert_eq!(body["model"], expected, "{reference}: {body}");
                if reference.starts_with("test/") {
                    // No suffix means off for general agents, not parent inheritance.
                    // Model-less custom profiles retain parent thinking instead.
                    assert_eq!(body["reasoning_effort"], effort, "{reference}: {body}");
                }
            }
        }
        assert_eq!(service.state().await.unwrap().model_name, parent.model_name);
        assert_eq!(service.state().await.unwrap().session_id, parent.session_id);
        assert_eq!(
            service.state().await.unwrap().thinking_level,
            parent.thinking_level
        );
        service
            .start_job(Job::Prompt("parent answer".into()))
            .await
            .unwrap();
        until(async || !service.state().await.unwrap().busy).await;
        assert_eq!(requests.lock().await[3]["model"], "selected-model");
        assert_eq!(requests.lock().await[3]["reasoning_effort"], "high");

        // A continued child keeps its selection, not the parent's new selection
        // or a newly changed subagent default.
        service
            .execute(Operation::SetModel("test/inherited-model".into()))
            .await
            .unwrap();
        {
            let mut data = service.shared.data.lock().await;
            let active = data.as_mut().unwrap();
            let mut config = serde_json::to_value(&active.config).unwrap();
            config["defaultSubagentModel"] = json!("test/selected-model");
            active.config = serde_json::from_value(config).unwrap();
        }
        tool(
            &service,
            "prompt_agent",
            json!({"id":ids[0],"message":"follow up"}),
        )
        .await;
        let done = tool(
            &service,
            "wait_agent",
            json!({"ids":[ids[0]],"timeout_ms":5000}),
        )
        .await;
        assert_eq!(done["agents"][0]["status"], "completed");
        let bodies = requests.lock().await;
        assert_eq!(bodies.len(), 5);
        assert_eq!(bodies[4]["model"], expected, "{reference}");
        if reference.starts_with("test/") {
            assert_eq!(bodies[4]["reasoning_effort"], "none", "{reference}");
        }
        assert!(bodies[4].to_string().contains("follow up"));
        drop(bodies);
        let fresh = spawn_and_wait(&service, json!({"message":"fresh child"})).await;
        assert_eq!(requests.lock().await[5]["model"], "selected-model");
        assert_eq!(requests.lock().await[5]["reasoning_effort"], "none");
        assert_ne!(fresh, ids[0]);
        assert_eq!(service.state().await.unwrap().model_name, "Inherited");
        service.close().await.unwrap();
        server.abort();
    }
}

#[tokio::test]
async fn configured_thinking_only_applies_to_general_subagents() {
    let (home, service, requests, server) = fixture(json!({"*":"allow"})).await;
    enable_test_model_reasoning(home.path()).await;
    tokio::fs::write(
        home.path().join(".config/sparrow/config.json"),
        serde_json::to_vec(&json!({
            "defaultModel":"test/inherited-model/off",
            "defaultSubagentModel":"test/subagent-model/high"
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    let directory = home.path().join(".config/sparrow/agents");
    tokio::fs::create_dir_all(&directory).await.unwrap();
    tokio::fs::write(
        directory.join("helper.md"),
        "---\nname: helper\n---\nHelp with tasks.",
    )
    .await
    .unwrap();
    tokio::fs::write(
        directory.join("reviewer.md"),
        "---\nname: reviewer\nthinking: low\n---\nReview code.",
    )
    .await
    .unwrap();
    service.execute(Operation::Reload).await.unwrap();
    let parent = service.state().await.unwrap();
    let mut ids = Vec::new();
    for args in [
        json!({"message":"answer"}),
        json!({"message":"answer","agent_type":"general"}),
        json!({"message":"answer","agent_type":"helper"}),
        json!({"message":"answer","agent_type":"reviewer"}),
    ] {
        ids.push(spawn_and_wait(&service, args).await);
    }
    {
        let bodies = requests.lock().await;
        assert_eq!(bodies.len(), 4);
        for (body, effort) in bodies.iter().zip(["high", "high", "none", "low"]) {
            assert_eq!(body["model"], "subagent-model");
            assert_eq!(body["reasoning_effort"], effort);
        }
    }
    // Continuing a child preserves both its selected model and suffix thinking.
    tool(
        &service,
        "prompt_agent",
        json!({"id":ids[0],"message":"follow up"}),
    )
    .await;
    let done = tool(
        &service,
        "wait_agent",
        json!({"ids":[ids[0]],"timeout_ms":5000}),
    )
    .await;
    assert_eq!(done["agents"][0]["status"], "completed");
    assert_eq!(requests.lock().await[4]["model"], "subagent-model");
    assert_eq!(requests.lock().await[4]["reasoning_effort"], "high");
    let state = service.state().await.unwrap();
    assert_eq!(state.model_name, parent.model_name);
    assert_eq!(state.session_id, parent.session_id);
    assert_eq!(state.thinking_level, "off");
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn configured_subagent_effort_value_encodes_high_with_custom_labels() {
    let (home, service, requests, server) = fixture(json!({"*":"allow"})).await;
    enable_test_model_reasoning(home.path()).await;
    let config_path = home.path().join(".config/sparrow/config.json");
    let mut config: Value =
        serde_json::from_slice(&tokio::fs::read(&config_path).await.unwrap()).unwrap();
    config["defaultSubagentModel"] = json!("test/subagent-model/high");
    tokio::fs::write(&config_path, serde_json::to_vec(&config).unwrap())
        .await
        .unwrap();
    let models_path = home.path().join(".config/sparrow/models.json");
    let mut models: Value =
        serde_json::from_slice(&tokio::fs::read(&models_path).await.unwrap()).unwrap();
    let model = models["providers"]["test"]["models"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|model| model["id"] == "subagent-model")
        .unwrap();
    model["thinkingLevelMap"] = json!({"off":"Thinking off", "high":"Thinking on"});
    tokio::fs::write(&models_path, serde_json::to_vec(&models).unwrap())
        .await
        .unwrap();
    let directory = home.path().join(".config/sparrow/agents");
    tokio::fs::create_dir_all(&directory).await.unwrap();
    for (name, metadata) in [
        ("helper", ""),
        ("reviewer", "thinking: high\n"),
        ("invalid", "thinking: Thinking on\n"),
    ] {
        tokio::fs::write(
            directory.join(format!("{name}.md")),
            format!("---\nname: {name}\n{metadata}---\nHelp with tasks."),
        )
        .await
        .unwrap();
    }
    service.execute(Operation::Reload).await.unwrap();
    let parent = service.state().await.unwrap();
    {
        let data = service.shared.data.lock().await;
        assert_eq!(
            data.as_ref()
                .unwrap()
                .config
                .default_subagent_model
                .as_deref(),
            Some("test/subagent-model/high")
        );
    }
    for (args, expected_level) in [
        (json!({"message":"answer"}), "high"),
        (json!({"message":"answer", "agent_type":"general"}), "high"),
        (json!({"message":"answer", "agent_type":"helper"}), "off"),
        (json!({"message":"answer", "agent_type":"reviewer"}), "high"),
    ] {
        let id = spawn_and_wait(&service, args).await;
        let child = service.task_state(&id).await.unwrap();
        assert_eq!(child.model_name, "Subagent");
        assert_eq!(child.thinking_level, expected_level);
    }
    {
        let bodies = requests.lock().await;
        assert_eq!(bodies.len(), 4);
        for (body, effort) in bodies.iter().zip(["high", "high", "none", "high"]) {
            assert_eq!(body["model"], "subagent-model");
            assert_eq!(body["reasoning_effort"], effort, "{body}");
        }
    }
    // Profile thinking rejects display labels and requires canonical effort keys.
    let rejected = dispatch(
        &service,
        "spawn_agent",
        json!({"message":"answer", "agent_type":"invalid"}),
    )
    .await;
    assert!(rejected.is_error, "{}", rejected.text);
    assert_eq!(requests.lock().await.len(), 4);
    let state = service.state().await.unwrap();
    assert_eq!(state.session_id, parent.session_id);
    assert_eq!(state.model_name, parent.model_name);
    assert_eq!(state.thinking_level, parent.thinking_level);
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn absent_null_and_blank_subagent_models_inherit_current_session_selection() {
    for overrides in [
        json!({}),
        json!({"defaultSubagentModel":null}),
        json!({"defaultSubagentModel":""}),
        json!({"defaultSubagentModel":" \t\n "}),
    ] {
        let (home, service, requests, server) =
            fixture_with_config(json!({"*":"allow"}), overrides.clone()).await;
        enable_test_model_reasoning(home.path()).await;
        let directory = home.path().join(".config/sparrow/agents");
        tokio::fs::create_dir_all(&directory).await.unwrap();
        tokio::fs::write(
            directory.join("helper.md"),
            "---\nname: helper\n---\nInherit the current session selection.",
        )
        .await
        .unwrap();
        service.execute(Operation::Reload).await.unwrap();
        service
            .execute(Operation::SetModel("test/selected-model".into()))
            .await
            .unwrap();
        service
            .execute(Operation::SetThinking("high".into()))
            .await
            .unwrap();
        for args in [
            json!({"message":"answer"}),
            json!({"message":"answer","agent_type":"general"}),
            json!({"message":"answer","agent_type":"helper"}),
        ] {
            spawn_and_wait(&service, args).await;
        }
        let bodies = requests.lock().await;
        assert_eq!(bodies.len(), 3);
        for body in bodies.iter() {
            assert_eq!(body["model"], "selected-model", "{overrides}: {body}");
            assert_eq!(body["reasoning_effort"], "high", "{overrides}: {body}");
        }
        drop(bodies);
        assert_eq!(service.state().await.unwrap().model_name, "Selected");
        assert_eq!(service.state().await.unwrap().thinking_level, "high");
        service.close().await.unwrap();
        server.abort();
    }
}

#[tokio::test]
async fn bare_and_malformed_subagent_models_are_rejected_on_load_and_reload() {
    for reference in [
        "subagent-model",
        "other-model",
        "ambiguous-model",
        "test/",
        "/subagent-model",
        "test/subagent-model/",
        "test/subagent-model/high/extra",
    ] {
        let (home, service, _, server) = fixture(json!({"*":"allow"})).await;
        let path = home.path().join(".config/sparrow/config.json");
        let mut config: Value =
            serde_json::from_slice(&tokio::fs::read(&path).await.unwrap()).unwrap();
        config["defaultSubagentModel"] = json!(reference);
        tokio::fs::write(&path, serde_json::to_vec(&config).unwrap())
            .await
            .unwrap();
        let parent = service.state().await.unwrap();
        assert!(
            service.execute(Operation::Reload).await.is_err(),
            "{reference}"
        );
        assert_eq!(service.state().await.unwrap().model_name, parent.model_name);
        assert_eq!(service.state().await.unwrap().session_id, parent.session_id);
        service.close().await.unwrap();
        let loaded = Service::new(home.path().into(), home.path().into()).unwrap();
        assert!(
            loaded
                .execute(Operation::Initialize { resume: false })
                .await
                .is_err(),
            "{reference}"
        );
        loaded.close().await.unwrap();
        server.abort();
    }
}

#[tokio::test]
async fn stale_subagent_models_are_disabled_on_load_and_reload() {
    for reference in ["test/missing-model/high", "missing/subagent-model"] {
        let (home, service, requests, server) = fixture_with_config(
            json!({"*":"allow"}),
            json!({"defaultSubagentModel":reference}),
        )
        .await;
        let id = spawn_and_wait(&service, json!({"message":"answer"})).await;
        assert_eq!(
            service.task_state(&id).await.unwrap().model_name,
            "Inherited"
        );
        assert_eq!(requests.lock().await[0]["model"], "inherited-model");
        service
            .execute(Operation::SetModel("test/selected-model".into()))
            .await
            .unwrap();
        service.execute(Operation::Reload).await.unwrap();
        spawn_and_wait(&service, json!({"message":"answer","agent_type":"general"})).await;
        assert_eq!(requests.lock().await[1]["model"], "selected-model");
        assert_eq!(service.state().await.unwrap().model_name, "Selected");
        // Also disable a previously valid default when its model disappears.
        let config_path = home.path().join(".config/sparrow/config.json");
        let mut config: Value =
            serde_json::from_slice(&tokio::fs::read(&config_path).await.unwrap()).unwrap();
        config["defaultSubagentModel"] = json!("test/subagent-model");
        tokio::fs::write(&config_path, serde_json::to_vec(&config).unwrap())
            .await
            .unwrap();
        service.execute(Operation::Reload).await.unwrap();
        spawn_and_wait(&service, json!({"message":"answer"})).await;
        assert_eq!(requests.lock().await[2]["model"], "subagent-model");
        let models_path = home.path().join(".config/sparrow/models.json");
        let mut models: Value =
            serde_json::from_slice(&tokio::fs::read(&models_path).await.unwrap()).unwrap();
        models["providers"]["test"]["models"]
            .as_array_mut()
            .unwrap()
            .retain(|model| model["id"] != "subagent-model");
        tokio::fs::write(&models_path, serde_json::to_vec(&models).unwrap())
            .await
            .unwrap();
        service.execute(Operation::Reload).await.unwrap();
        spawn_and_wait(&service, json!({"message":"answer"})).await;
        assert_eq!(requests.lock().await[3]["model"], "selected-model");
        assert_eq!(service.state().await.unwrap().model_name, "Selected");
        service.close().await.unwrap();
        server.abort();
    }
}

#[tokio::test]
async fn unsupported_subagent_thinking_is_normalized_off_on_load_and_reload() {
    for reference in ["test/subagent-model/high", "test/subagent-model/unknown"] {
        let (home, service, requests, server) = fixture_with_config(
            json!({"*":"allow"}),
            json!({"defaultSubagentModel":reference}),
        )
        .await;
        let id = spawn_and_wait(&service, json!({"message":"answer"})).await;
        let child = service.task_state(&id).await.unwrap();
        assert_eq!(child.model_name, "Subagent");
        assert_eq!(child.thinking_level, "off");
        // Unknown thinking remains off even on a reasoning-capable model.
        // Supported high becomes high on reload, then off if support disappears.
        enable_test_model_reasoning(home.path()).await;
        service.execute(Operation::Reload).await.unwrap();
        let id = spawn_and_wait(&service, json!({"message":"answer"})).await;
        let expected = if reference.ends_with("/high") {
            "high"
        } else {
            "off"
        };
        assert_eq!(
            service.task_state(&id).await.unwrap().thinking_level,
            expected
        );
        let models_path = home.path().join(".config/sparrow/models.json");
        let mut models: Value =
            serde_json::from_slice(&tokio::fs::read(&models_path).await.unwrap()).unwrap();
        for model in models["providers"]["test"]["models"]
            .as_array_mut()
            .unwrap()
        {
            model["reasoning"] = json!(false);
        }
        tokio::fs::write(models_path, serde_json::to_vec(&models).unwrap())
            .await
            .unwrap();
        service.execute(Operation::Reload).await.unwrap();
        let id = spawn_and_wait(&service, json!({"message":"answer","agent_type":"general"})).await;
        assert_eq!(service.task_state(&id).await.unwrap().thinking_level, "off");
        let bodies = requests.lock().await;
        assert_eq!(bodies.len(), 3);
        for body in bodies.iter() {
            assert_eq!(body["model"], "subagent-model");
        }
        assert!(bodies[0].get("reasoning_effort").is_none());
        assert_eq!(
            bodies[1]["reasoning_effort"],
            if expected == "off" { "none" } else { expected }
        );
        assert!(bodies[2].get("reasoning_effort").is_none());
        drop(bodies);
        assert_eq!(service.state().await.unwrap().thinking_level, "off");
        service.close().await.unwrap();
        server.abort();
    }
}

#[tokio::test]
async fn child_permission_is_visible_survives_foreground_cancel_and_inherits_session_grants() {
    let (home, service, _, server) = fixture(json!({"*":"allow","write":"ask"})).await;
    let id = tool(&service, "spawn_agent", json!({"message":"write-file"})).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(async || service.state().await.unwrap().permission_request.is_some()).await;
    let request = service.state().await.unwrap().permission_request.unwrap();
    assert_eq!(request.tool, "write");
    let progress = tool(&service, "view_agent", json!({"id":id})).await;
    assert_eq!(
        progress["agents"][0]["progress"]["phase"],
        "awaiting_permission"
    );
    assert_eq!(progress["agents"][0]["tool_calls"]["write"], 1);
    assert_eq!(
        service.state().await.unwrap().background_tasks[0]
            .progress
            .as_ref()
            .unwrap()["phase"],
        "awaiting_permission"
    );
    service.cancel().await.unwrap();
    assert_eq!(
        service
            .state()
            .await
            .unwrap()
            .permission_request
            .unwrap()
            .id,
        request.id
    );
    service
        .execute(Operation::RespondPermission {
            id: request.id,
            decision: PermissionDecision::AllowSession,
            reason: None,
        })
        .await
        .unwrap();
    let done = tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"timeout_ms":5000}),
    )
    .await;
    assert_eq!(done["agents"][0]["status"], "completed");
    assert_eq!(done["agents"][0]["tool_calls"]["write"], 1);
    assert_eq!(done["agents"][0]["tool_results"]["completed"], 1);
    assert_eq!(done["agents"][0]["tool_results"]["errors"], 0);
    assert_eq!(
        tokio::fs::read_to_string(home.path().join("child.txt"))
            .await
            .unwrap(),
        "child output"
    );
    tool(
        &service,
        "prompt_agent",
        json!({"id":id,"message":"write-file"}),
    )
    .await;
    let done = tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"timeout_ms":5000}),
    )
    .await;
    assert_eq!(done["agents"][0]["status"], "completed");
    assert!(service.state().await.unwrap().permission_request.is_none());
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn wait_timeout_does_not_stop_agent_interrupt_replaces_turn_and_nesting_is_rejected() {
    let (home, service, _, server) = fixture(json!({"*":"allow"})).await;
    let id = tool(&service, "spawn_agent", json!({"message":"hold"})).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(async || home.path().join("agent-ready").exists()).await;
    let timeout = tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"until_done":false,"timeout_ms":10}),
    )
    .await;
    assert_eq!(timeout["timed_out"], true);
    assert_eq!(timeout["agents"][0]["status"], "running");
    assert_eq!(
        timeout["agents"][0]["progress"]["pending_tools"],
        json!([tools::SHELL_TOOL])
    );
    let task = service.shared.background.get(&id).unwrap();
    let Kind::Agent(child) = &task.kind else {
        panic!()
    };
    assert!(
        child
            .spawn_subagent(serde_json::from_value(json!({"message":"nested"})).unwrap())
            .await
            .is_err()
    );
    assert!(
        service
            .background_tool(
                "prompt_agent",
                json!({"id":id,"message":"answer"}),
                &CancellationToken::new()
            )
            .await
            .is_err()
    );
    tool(
        &service,
        "prompt_agent",
        json!({"id":id,"message":"answer","interrupt":true}),
    )
    .await;
    let done = tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"timeout_ms":5000}),
    )
    .await;
    assert_eq!(done["agents"][0]["status"], "completed");
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn aborting_the_main_turn_stops_its_subagents_and_keeps_background_commands() {
    let (home, service, _, server) = fixture(json!({"*":"allow"})).await;
    let command = if cfg!(windows) {
        "while (-not (Test-Path release)) { Start-Sleep -Milliseconds 10 }; [Console]::Write('shell-done')"
    } else {
        "while [ ! -f release ]; do sleep 0.01; done; printf shell-done"
    };
    let launch = start_background(&service, json!({"command": command}), home.path())
        .await
        .unwrap();
    let shell = json(&launch.text)["id"].as_str().unwrap().to_owned();
    let id = tool(&service, "spawn_agent", json!({"message":"hold"})).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(async || home.path().join("agent-ready").exists()).await;
    service.call("agent.cancel", json!({})).await.unwrap();
    // The aborted turn stops the subagent it spawned...
    let agent = tool(&service, "view_agent", json!({"id":id})).await;
    assert_eq!(agent["agents"][0]["status"], "cancelled");
    let resumed = tool(
        &service,
        "prompt_agent",
        json!({"id":id,"message":"answer"}),
    )
    .await;
    assert_eq!(resumed["conversation"], "continued");
    assert_eq!(resumed["turn"], 2);
    // ...and leaves the detached shell job alone to finish on its own.
    let running = tool(&service, "view_background", json!({"id":shell})).await;
    assert_eq!(running["backgrounds"][0]["status"], "running");
    tokio::fs::write(home.path().join("release"), "")
        .await
        .unwrap();
    until(async || {
        tool(&service, "view_background", json!({"id":shell})).await["backgrounds"][0]["status"]
            == "completed"
    })
    .await;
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
async fn background_launch_is_permission_gated_and_results_survive_foreground_cancel() {
    let (home, service, _, server) = fixture(json!({"*":"allow"})).await;
    let forbidden_cmd = if cfg!(windows) {
        "Set-Content -NoNewline -Path forbidden -Value ''"
    } else {
        "touch forbidden"
    };
    let rejected = dispatch_escalated(
        &service,
        tools::SHELL_TOOL,
        json!({
            "command":forbidden_cmd,"background":true,
            "sandbox_permissions":"danger-full-access",
            "justification":"covered by the background approval test"
        }),
        PermissionDecision::Deny,
    )
    .await;
    assert!(rejected.is_error, "{}", rejected.text);
    assert!(rejected.text.contains("Permission denied"));
    assert!(!home.path().join("forbidden").exists());
    assert!(service.state().await.unwrap().background_tasks.is_empty());
    let command = if cfg!(windows) {
        "while (-not (Test-Path release)) { Start-Sleep -Milliseconds 10 }; [Console]::Write('background-result')"
    } else {
        "while [ ! -f release ]; do sleep 0.01; done; printf background-result"
    };
    let launch = dispatch_escalated(
        &service,
        tools::SHELL_TOOL,
        json!({
            "command":command,"background":true,
            "sandbox_permissions":"danger-full-access",
            "justification":"covered by the background approval test"
        }),
        PermissionDecision::AllowOnce,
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
    // Background shells inherit the workspace sandbox and need no approval.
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
async fn concurrent_agents_serialize_permissions_and_share_queued_session_approval() {
    let (_home, service, requests, server) = fixture(json!({"*":"allow","write":"ask"})).await;
    let first = tool(&service, "spawn_agent", json!({"message":"write-file"})).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(async || service.state().await.unwrap().permission_request.is_some()).await;
    let request = service.state().await.unwrap().permission_request.unwrap();
    assert_eq!(request.agent_id.as_deref(), Some(first.as_str()));
    tool(&service, "spawn_agent", json!({"message":"write-file"})).await;
    until(async || requests.lock().await.len() >= 2).await;
    // Both models dispatched write, but only the first agent may publish a
    // dialog. The queued second agent must observe the resulting session grant.
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(
        service
            .state()
            .await
            .unwrap()
            .permission_request
            .unwrap()
            .id,
        request.id
    );
    service
        .start_job(Job::Prompt("answer".into()))
        .await
        .unwrap();
    until(async || !service.state().await.unwrap().busy).await;
    assert_eq!(
        service
            .state()
            .await
            .unwrap()
            .permission_request
            .unwrap()
            .id,
        request.id
    );
    service
        .execute(Operation::RespondPermission {
            id: request.id,
            decision: PermissionDecision::AllowSession,
            reason: None,
        })
        .await
        .unwrap();
    until(async || {
        service
            .state()
            .await
            .unwrap()
            .background_tasks
            .iter()
            .all(|task| task.status == "completed")
    })
    .await;
    assert!(service.state().await.unwrap().permission_request.is_none());
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn exit_stops_owned_background_descendants_even_with_parent_session_lock_held() {
    let (home, service, _, server) = fixture(json!({"*":"allow"})).await;
    let id = tool(&service, "spawn_agent", json!({"message":"hold"})).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(async || home.path().join("agent-ready").exists()).await;
    let task = service.shared.background.get(&id).unwrap();
    let Kind::Agent(child) = &task.kind else {
        panic!()
    };
    let command = if cfg!(windows) {
        "Set-Content -NoNewline -Path nested-ready -Value ready; while (-not (Test-Path release)) { Start-Sleep -Milliseconds 10 }; Set-Content -NoNewline -Path escaped -Value ''"
    } else {
        "(while [ ! -f release ]; do sleep 0.01; done; touch escaped) & printf ready > nested-ready; wait"
    };
    start_background(child, json!({"command": command}), home.path())
        .await
        .unwrap();
    until(async || home.path().join("nested-ready").exists()).await;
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
async fn custom_profiles_select_models_thinking_and_prompts_without_changing_parent() {
    let (home, service, requests, server) = fixture_with_config(
        json!({"*":"allow"}),
        json!({"defaultSubagentModel":"test/subagent-model"}),
    )
    .await;
    let directory = home.path().join(".config/sparrow/agents");
    tokio::fs::create_dir_all(&directory).await.unwrap();
    let profile = directory.join("reviewer.md");
    tokio::fs::write(&profile, "---\nname: audit\ndisplay_name: Security reviewer\ndescription: Review code for vulnerabilities\nmodel: test/review-model\nthinking: high\n---\nYou are a security auditor.").await.unwrap();
    let models_path = home.path().join(".config/sparrow/models.json");
    let mut models: Value =
        serde_json::from_slice(&tokio::fs::read(&models_path).await.unwrap()).unwrap();
    models["providers"]["test"]["models"].as_array_mut().unwrap().push(json!({"id":"review-model","name":"Review","reasoning":true,"contextWindow":100000,"maxTokens":4096}));
    tokio::fs::write(&models_path, serde_json::to_vec(&models).unwrap())
        .await
        .unwrap();
    tokio::fs::write(
        home.path().join("AGENTS.md"),
        "Parent workspace instructions",
    )
    .await
    .unwrap();
    service.execute(Operation::Reload).await.unwrap();
    let parent = service.state().await.unwrap();
    {
        let data = service.shared.data.lock().await;
        let declarations = data.as_ref().unwrap().session.current_tools();
        let spawn = declarations
            .iter()
            .find(|tool| tool.name == "spawn_agent")
            .unwrap();
        assert!(
            spawn.parameters["properties"]["agent_type"]["description"]
                .as_str()
                .unwrap()
                .contains("audit: Review code")
        );
        assert!(!spawn.description.contains("audit: Review code"));
        assert!(
            spawn
                .description
                .contains("Default to doing the work yourself")
        );
        assert!(spawn.description.contains(
            "the parent owns synthesis, integration, conflict resolution and final validation"
        ));
        assert!(
            spawn.parameters["properties"]["agent_type"]["enum"]
                .as_array()
                .unwrap()
                .contains(&json!("audit"))
        );
    }
    let launch = dispatch(
        &service,
        "spawn_agent",
        json!({"message":"answer","agent_type":"audit"}),
    )
    .await;
    assert!(!launch.is_error, "{}", launch.text);
    let id = json(&launch.text)["id"].as_str().unwrap().to_owned();
    tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"timeout_ms":5000}),
    )
    .await;
    let bodies = requests.lock().await;
    assert_eq!(bodies[0]["model"], "review-model");
    assert_eq!(bodies[0]["reasoning_effort"], "high");
    assert!(
        bodies[0]
            .to_string()
            .contains("You are a security auditor.")
    );
    assert!(
        bodies[0]
            .to_string()
            .contains("Parent workspace instructions")
    );
    drop(bodies);
    let child = service.task_state(&id).await.unwrap();
    assert_eq!(child.model_name, "Review");
    assert_eq!(child.thinking_level, "high");
    assert_eq!(child.session_title, "Security reviewer");
    assert_eq!(service.state().await.unwrap().model_name, parent.model_name);
    assert_eq!(
        service.state().await.unwrap().thinking_level,
        parent.thinking_level
    );
    assert!(
        service
            .background_tool(
                "spawn_agent",
                json!({"message":"answer","agent_type":"missing"}),
                &CancellationToken::new()
            )
            .await
            .is_err()
    );
    tokio::fs::write(
        &profile,
        "---\nname: audit\nunsupported_setting: true\n---\n",
    )
    .await
    .unwrap();
    assert!(service.execute(Operation::Reload).await.is_err());
    assert!(
        service
            .shared
            .data
            .lock()
            .await
            .as_ref()
            .unwrap()
            .agents
            .iter()
            .any(|agent| agent.name == "audit")
    );
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn inspecting_and_messaging_a_child_does_not_block_or_replace_main_conversation() {
    let (home, service, _, server) = fixture(json!({"*":"allow"})).await;
    let parent = service.state().await.unwrap().session_id;
    let id = tool(&service, "spawn_agent", json!({"message":"hold"})).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(async || home.path().join("agent-ready").exists()).await;
    assert!(service.task_state(&id).await.unwrap().busy);
    service
        .start_job(Job::Prompt("main independent work".into()))
        .await
        .unwrap();
    until(async || !service.state().await.unwrap().busy).await;
    assert!(service.task_state(&id).await.unwrap().busy);
    assert_eq!(service.state().await.unwrap().session_id, parent);
    service
        .background_tool(
            "prompt_agent",
            json!({"id":id,"message":"follow up","interrupt":true}),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"timeout_ms":5000}),
    )
    .await;
    let child = service.task_state(&id).await.unwrap();
    assert!(!child.busy);
    assert!(
        child
            .items
            .iter()
            .any(|item| item.kind == crate::protocol::ItemKind::User && item.text == "follow up")
    );
    assert!(
        !service
            .history()
            .await
            .unwrap()
            .iter()
            .any(|message| message.text == "follow up")
    );
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn task_and_agent_limits_are_bounded_and_cancel_releases_slots() {
    let (_home, service, _, server) = fixture(json!({"*":"allow"})).await;
    let mut ids = Vec::new();
    for _ in 0..MAX_AGENTS {
        ids.push(
            tool(&service, "spawn_agent", json!({"message":"answer"})).await["id"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    assert!(
        service
            .spawn_subagent(serde_json::from_value(json!({"message":"one too many"})).unwrap())
            .await
            .is_err()
    );
    tool(&service, "close_agent", json!({"id":ids[0]})).await;
    assert!(
        service
            .spawn_subagent(serde_json::from_value(json!({"message":"replacement"})).unwrap())
            .await
            .is_ok()
    );
    service.stop_background().await.unwrap();
    for _ in 0..MAX_TASKS {
        let task = Arc::new(Task {
            name: String::new(),
            description: String::new(),
            kind: Kind::Shell {
                cancel: CancellationToken::new(),
                result: watch::channel(None).1,
                job: Mutex::new(None),
            },
        });
        service
            .shared
            .background
            .insert(uuid::Uuid::new_v4().to_string(), task)
            .unwrap();
    }
    let command = if cfg!(windows) { "$true" } else { "true" };
    assert!(
        start_background(
            &service,
            json!({"command": command}),
            Path::new(&service.state().await.unwrap().cwd)
        )
        .await
        .is_err()
    );
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn closed_subagent_retains_list_entry_snapshot_and_rejects_prompts_idempotently() {
    let (_home, service, _requests, server) = fixture(json!({"*":"allow"})).await;
    let id = spawn_and_wait(&service, json!({"message":"answer"})).await;

    // Verify task is initially a live agent
    {
        let task = service.shared.background.get(&id).unwrap();
        assert!(matches!(task.kind, Kind::Agent(_)));
    }

    // Close the completed agent
    let closed = tool(&service, "close_agent", json!({"id":id})).await;
    assert_eq!(closed["id"], id);
    assert_eq!(closed["status"], "closed");
    assert_eq!(closed["last_turn_status"], "completed");

    // Live Agent is replaced by Kind::ClosedAgent in background registry
    {
        let task = service.shared.background.get(&id).unwrap();
        assert!(matches!(task.kind, Kind::ClosedAgent(_)));
    }

    // Retained in state.background_tasks
    let state = service.state().await.unwrap();
    assert_eq!(state.background_tasks.len(), 1);
    assert_eq!(state.background_tasks[0].id, id);
    assert_eq!(state.background_tasks[0].status, "closed");

    // Retained in view_agent({}) summary of all agents
    let all = tool(&service, "view_agent", json!({})).await;
    let agents = all["agents"].as_array().unwrap();
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0]["id"], id);
    assert_eq!(agents[0]["status"], "closed");
    assert_eq!(agents[0]["last_turn_status"], "completed");

    // Retained in view_agent with single id
    let single = tool(&service, "view_agent", json!({"id":id})).await;
    assert_eq!(single["agents"][0]["id"], id);
    assert_eq!(single["agents"][0]["status"], "closed");
    assert_eq!(single["agents"][0]["last_turn_status"], "completed");

    // Retained in view_agent with multi ids
    let multi = tool(&service, "view_agent", json!({"ids":[id]})).await;
    assert_eq!(multi["agents"][0]["id"], id);
    assert_eq!(multi["agents"][0]["status"], "closed");

    // wait_agent returns terminal closed immediately without timeout
    let wait_ag = tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"timeout_ms":5000}),
    )
    .await;
    assert_eq!(wait_ag["timed_out"], false);
    assert_eq!(wait_ag["agents"][0]["status"], "closed");

    // Background wait and view tools reject agent ID
    assert!(
        service
            .background_tool(
                "wait_background",
                json!({"id":id}),
                &CancellationToken::new()
            )
            .await
            .is_err()
    );
    assert!(
        service
            .background_tool(
                "wait_background",
                json!({"ids":[id]}),
                &CancellationToken::new()
            )
            .await
            .is_err()
    );
    assert!(
        service
            .background_tool(
                "view_background",
                json!({"id":id}),
                &CancellationToken::new()
            )
            .await
            .is_err()
    );

    // task_state(id) is still inspectable with immutable AgentState
    let child_state = service.task_state(&id).await.unwrap();
    assert_eq!(child_state.session_id, id);
    assert!(!child_state.busy);
    assert_eq!(child_state.session_title, "General");
    assert!(
        child_state
            .items
            .iter()
            .any(|item| item.kind == crate::protocol::ItemKind::User && item.text == "answer")
    );

    // view_agent with view=reply pages the closed agent's reply
    let reply_view = tool(&service, "view_agent", json!({"id":id,"view":"reply"})).await;
    assert_eq!(reply_view["page"]["output"], "child answer");
    assert_eq!(reply_view["status"], "closed");
    assert_eq!(reply_view["last_turn_status"], "completed");

    // view_agent with view=transcript pages the closed agent's transcript
    let transcript_view = tool(&service, "view_agent", json!({"id":id,"view":"transcript"})).await;
    assert!(
        transcript_view["page"]["output"]
            .as_str()
            .unwrap()
            .contains("answer")
    );

    // prompt_agent rejects closed subagent
    let prompt_err = service
        .background_tool(
            "prompt_agent",
            json!({"id":id,"message":"more work"}),
            &CancellationToken::new(),
        )
        .await;
    assert!(prompt_err.is_err());
    let err_msg = prompt_err.err().unwrap().to_string();
    assert!(
        err_msg.contains("closed") || err_msg.contains("Subagent is closed"),
        "{err_msg}"
    );

    // Repeated close is idempotent via close_agent
    let repeated = tool(&service, "close_agent", json!({"id":id})).await;
    assert_eq!(repeated["status"], "closed");
    assert_eq!(repeated["last_turn_status"], "completed");

    // stop_background rejects agent id
    assert!(
        service
            .background_tool(
                "stop_background",
                json!({"id":id}),
                &CancellationToken::new()
            )
            .await
            .is_err()
    );

    // Closed subagent still retained in registry
    assert_eq!(service.state().await.unwrap().background_tasks.len(), 1);

    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn closing_running_agent_cancels_turn_and_retains_closed_entry_with_cancelled_status() {
    let (home, service, _requests, server) = fixture(json!({"*":"allow"})).await;
    let id = tool(&service, "spawn_agent", json!({"message":"hold"})).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(async || home.path().join("agent-ready").exists()).await;

    // Verify it is actively running
    assert!(service.task_state(&id).await.unwrap().busy);
    let view_running = tool(&service, "view_agent", json!({"id":id})).await;
    assert_eq!(view_running["agents"][0]["status"], "running");

    // Close the actively running agent
    let closed = tool(&service, "close_agent", json!({"id":id})).await;
    assert_eq!(closed["id"], id);
    assert_eq!(closed["status"], "closed");
    assert_eq!(closed["last_turn_status"], "cancelled");

    // Replaced by Kind::ClosedAgent in background registry
    {
        let task = service.shared.background.get(&id).unwrap();
        assert!(matches!(task.kind, Kind::ClosedAgent(_)));
    }

    // Retained in background_tasks with status closed
    let state = service.state().await.unwrap();
    assert_eq!(state.background_tasks.len(), 1);
    assert_eq!(state.background_tasks[0].id, id);
    assert_eq!(state.background_tasks[0].status, "closed");

    // view_agent reports status closed and last_turn_status cancelled
    let view_closed = tool(&service, "view_agent", json!({"id":id})).await;
    assert_eq!(view_closed["agents"][0]["status"], "closed");
    assert_eq!(view_closed["agents"][0]["last_turn_status"], "cancelled");

    // task_state is inspectable and no longer busy
    let child_state = service.task_state(&id).await.unwrap();
    assert_eq!(child_state.session_id, id);
    assert!(!child_state.busy);

    // prompt_agent rejects
    assert!(
        service
            .background_tool(
                "prompt_agent",
                json!({"id":id,"message":"resume"}),
                &CancellationToken::new()
            )
            .await
            .is_err()
    );

    // Repeated close is idempotent
    let closed_again = tool(&service, "close_agent", json!({"id":id})).await;
    assert_eq!(closed_again["status"], "closed");
    assert_eq!(closed_again["last_turn_status"], "cancelled");

    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn closed_agents_consume_no_slots_allowing_full_live_capacity_and_shell_cancel_removes() {
    let (home, service, _requests, server) = fixture(json!({"*":"allow"})).await;

    // Spawn up to MAX_AGENTS (6) subagents
    let mut ids = Vec::new();
    for _ in 0..MAX_AGENTS {
        ids.push(spawn_and_wait(&service, json!({"message":"answer"})).await);
    }
    assert_eq!(ids.len(), MAX_AGENTS);

    // Spawning a 7th agent fails because live agent limit is reached
    assert!(
        service
            .spawn_subagent(serde_json::from_value(json!({"message":"overflow"})).unwrap())
            .await
            .is_err()
    );

    // Batch close releases both slots and retains both read-only snapshots.
    let closed = tool(&service, "close_agent", json!({"ids":[ids[0], ids[1]]})).await;
    assert_eq!(closed["agents"][0]["status"], "closed");
    assert_eq!(closed["agents"][1]["status"], "closed");

    // Both closed agents remain in the registry (total 6 tasks: 4 live + 2 closed)
    let state = service.state().await.unwrap();
    assert_eq!(state.background_tasks.len(), 6);
    let closed_count = state
        .background_tasks
        .iter()
        .filter(|t| t.status == "closed")
        .count();
    let live_count = state
        .background_tasks
        .iter()
        .filter(|t| t.status == "completed")
        .count();
    assert_eq!(closed_count, 2);
    assert_eq!(live_count, 4);

    // We can now spawn 2 new subagents to fill the live slots back up to 6!
    let _id_new1 = spawn_and_wait(&service, json!({"message":"answer"})).await;
    let _id_new2 = spawn_and_wait(&service, json!({"message":"answer"})).await;

    // Registry now has 8 tasks: 6 live agents + 2 retained closed agents!
    let state = service.state().await.unwrap();
    assert_eq!(state.background_tasks.len(), 8);
    let total_live = state
        .background_tasks
        .iter()
        .filter(|t| t.status == "completed")
        .count();
    let total_closed = state
        .background_tasks
        .iter()
        .filter(|t| t.status == "closed")
        .count();
    assert_eq!(total_live, 6);
    assert_eq!(total_closed, 2);

    // Attempting a 7th live agent fails again because live slot limit is 6
    assert!(
        service
            .spawn_subagent(serde_json::from_value(json!({"message":"overflow again"})).unwrap())
            .await
            .is_err()
    );

    // Background-command capacity is independent of live and closed subagents.
    let mut shell_handles = Vec::new();
    for _ in 0..MAX_TASKS {
        let task = Arc::new(Task {
            name: String::new(),
            description: String::new(),
            kind: Kind::Shell {
                cancel: CancellationToken::new(),
                result: watch::channel(None).1,
                job: Mutex::new(None),
            },
        });
        let shell_id = uuid::Uuid::new_v4().to_string();
        service
            .shared
            .background
            .insert(shell_id.clone(), task)
            .unwrap();
        shell_handles.push(shell_id);
    }
    // All 64 background slots coexist with 6 live and 2 closed subagents.
    assert_eq!(
        service.shared.background.0.lock().unwrap().len(),
        MAX_TASKS + MAX_AGENTS + 2
    );
    // Another background command must fail without consuming an agent slot.
    let extra_task = Arc::new(Task {
        name: String::new(),
        description: String::new(),
        kind: Kind::Shell {
            cancel: CancellationToken::new(),
            result: watch::channel(None).1,
            job: Mutex::new(None),
        },
    });
    assert!(
        service
            .shared
            .background
            .insert(uuid::Uuid::new_v4().to_string(), extra_task)
            .is_err()
    );

    // Clean up extra shell tasks from registry
    for sh_id in shell_handles {
        service.shared.background.0.lock().unwrap().remove(&sh_id);
    }

    // Contrast with background shell tasks: stop_background removes shell tasks completely
    let command = if cfg!(windows) {
        "while (-not (Test-Path release)) { Start-Sleep -Milliseconds 10 }; [Console]::Write('shell-done')"
    } else {
        "while [ ! -f release ]; do sleep 0.01; done; printf shell-done"
    };
    let launch = start_background(&service, json!({"command": command}), home.path())
        .await
        .unwrap();
    let shell_id = json(&launch.text)["id"].as_str().unwrap().to_owned();

    // Shell task is present in background_tasks (now 9 tasks total: 6 live + 2 closed + 1 shell)
    assert_eq!(service.state().await.unwrap().background_tasks.len(), 9);
    assert!(
        service
            .state()
            .await
            .unwrap()
            .background_tasks
            .iter()
            .any(|t| t.id == shell_id && t.kind == tools::SHELL_TOOL)
    );

    // Cancel shell task via stop_background: it must be completely removed, NOT retained as closed
    let cancel_shell = tool(&service, "stop_background", json!({"id":shell_id})).await;
    assert_eq!(cancel_shell["status"], "cancelled");
    assert!(cancel_shell.get("last_turn_status").is_none());

    // Shell task is completely gone from background_tasks (back to 8 tasks)
    let state_after_shell = service.state().await.unwrap();
    assert_eq!(state_after_shell.background_tasks.len(), 8);
    assert!(
        !state_after_shell
            .background_tasks
            .iter()
            .any(|t| t.id == shell_id)
    );
    assert!(service.shared.background.get(&shell_id).is_err());

    // Closed subagents ids[0] and ids[1] are still retained
    assert!(service.shared.background.get(&ids[0]).is_ok());
    assert!(service.shared.background.get(&ids[1]).is_ok());

    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn stop_background_and_session_replacement_clear_closed_agent_registry() {
    let (_home, service, _requests, server) = fixture(json!({"*":"allow"})).await;
    let parent_id = service.state().await.unwrap().session_id;

    // Spawn and close a subagent
    let id = spawn_and_wait(&service, json!({"message":"answer"})).await;
    let closed = tool(&service, "close_agent", json!({"id":id})).await;
    assert_eq!(closed["status"], "closed");
    assert_eq!(service.state().await.unwrap().background_tasks.len(), 1);

    // stop_background clears the registry completely
    service.stop_background().await.unwrap();
    assert!(service.state().await.unwrap().background_tasks.is_empty());
    assert!(service.shared.background.0.lock().unwrap().is_empty());
    assert!(service.shared.background.get(&id).is_err());

    // Spawn and close another subagent in this session
    let id2 = spawn_and_wait(&service, json!({"message":"answer"})).await;
    tool(&service, "close_agent", json!({"id":id2})).await;
    assert_eq!(service.state().await.unwrap().background_tasks.len(), 1);

    // Session replacement (NewSession) clears the background registry
    service.execute(Operation::NewSession).await.unwrap();
    assert!(service.state().await.unwrap().background_tasks.is_empty());
    assert!(service.shared.background.0.lock().unwrap().is_empty());

    // The closed subagents do not leak into the new session
    assert!(
        service
            .background_tool("view_agent", json!({"id":id2}), &CancellationToken::new())
            .await
            .is_err()
    );

    // Resuming the original parent session loads the archived agent with status "archived"
    service
        .execute(Operation::ResumeSession(parent_id))
        .await
        .unwrap();
    // Live registry in resumed session starts clean
    assert!(service.state().await.unwrap().background_tasks.is_empty());
    // Querying the archived agent via view_agent loads from store with status "archived"
    let archived = tool(&service, "view_agent", json!({"id":id})).await;
    assert_eq!(archived["agents"][0]["status"], "archived");
    // Background tools cannot read agent archive
    assert!(
        service
            .background_tool(
                "view_background",
                json!({"id":id}),
                &CancellationToken::new()
            )
            .await
            .is_err()
    );

    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn cross_kind_tool_invocations_fail_atomically_without_side_effects() {
    let (home, service, _requests, server) = fixture(json!({"*":"allow"})).await;
    let agent_id = spawn_and_wait(&service, json!({"message":"answer"})).await;
    let command = if cfg!(windows) {
        "[Console]::Write('shell-result')"
    } else {
        "printf shell-result"
    };
    let shell = json(
        &start_background(&service, json!({"command": command}), home.path())
            .await
            .unwrap()
            .text,
    );
    let shell_id = shell["id"].as_str().unwrap().to_owned();

    // 1. prompt_agent rejects shell ID
    let prompt_err = service
        .background_tool(
            "prompt_agent",
            json!({"id":shell_id,"message":"hello"}),
            &CancellationToken::new(),
        )
        .await;
    assert!(prompt_err.is_err());

    // 2. stop_background rejects agent ID
    let stop_err = service
        .background_tool(
            "stop_background",
            json!({"id":agent_id}),
            &CancellationToken::new(),
        )
        .await;
    assert!(stop_err.is_err());

    // 3. close_agent rejects shell ID
    let close_err = service
        .background_tool(
            "close_agent",
            json!({"id":shell_id}),
            &CancellationToken::new(),
        )
        .await;
    assert!(close_err.is_err());

    // 4. wait_agent rejects shell ID
    let wait_ag_err = service
        .background_tool(
            "wait_agent",
            json!({"ids":[shell_id]}),
            &CancellationToken::new(),
        )
        .await;
    assert!(wait_ag_err.is_err());

    // 5. wait_background rejects agent ID
    let wait_bg_err1 = service
        .background_tool(
            "wait_background",
            json!({"id":agent_id}),
            &CancellationToken::new(),
        )
        .await;
    assert!(wait_bg_err1.is_err());
    let wait_bg_err2 = service
        .background_tool(
            "wait_background",
            json!({"ids":[agent_id]}),
            &CancellationToken::new(),
        )
        .await;
    assert!(wait_bg_err2.is_err());

    // 6. Mixed list to wait_agent fails atomically
    let mixed_wait_ag = service
        .background_tool(
            "wait_agent",
            json!({"ids":[agent_id, shell_id]}),
            &CancellationToken::new(),
        )
        .await;
    assert!(mixed_wait_ag.is_err());

    // 7. Mixed list to wait_background fails atomically
    let mixed_wait_bg = service
        .background_tool(
            "wait_background",
            json!({"ids":[shell_id, agent_id]}),
            &CancellationToken::new(),
        )
        .await;
    assert!(mixed_wait_bg.is_err());

    // 8. view_agent rejects shell ID (single and mixed)
    assert!(
        service
            .background_tool(
                "view_agent",
                json!({"id":shell_id}),
                &CancellationToken::new(),
            )
            .await
            .is_err()
    );
    assert!(
        service
            .background_tool(
                "view_agent",
                json!({"ids":[shell_id]}),
                &CancellationToken::new(),
            )
            .await
            .is_err()
    );
    assert!(
        service
            .background_tool(
                "view_agent",
                json!({"ids":[agent_id, shell_id]}),
                &CancellationToken::new(),
            )
            .await
            .is_err()
    );

    // 9. view_background rejects agent ID (single and mixed)
    assert!(
        service
            .background_tool(
                "view_background",
                json!({"id":agent_id}),
                &CancellationToken::new(),
            )
            .await
            .is_err()
    );
    assert!(
        service
            .background_tool(
                "view_background",
                json!({"ids":[agent_id]}),
                &CancellationToken::new(),
            )
            .await
            .is_err()
    );
    assert!(
        service
            .background_tool(
                "view_background",
                json!({"ids":[shell_id, agent_id]}),
                &CancellationToken::new(),
            )
            .await
            .is_err()
    );

    // 10. {} lists only own kind
    let agent_list = tool(&service, "view_agent", json!({})).await;
    let agents = agent_list["agents"].as_array().unwrap();
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0]["id"], agent_id);
    assert!(agent_list.get("backgrounds").is_none());

    let bg_list = tool(&service, "view_background", json!({})).await;
    let bgs = bg_list["backgrounds"].as_array().unwrap();
    assert_eq!(bgs.len(), 1);
    assert_eq!(bgs[0]["id"], shell_id);
    assert!(bg_list.get("agents").is_none());

    // 11. Verify neither task suffered side effects
    let agent_view = tool(&service, "view_agent", json!({"id":agent_id})).await;
    assert_eq!(agent_view["agents"][0]["id"], agent_id);
    assert_eq!(agent_view["agents"][0]["status"], "completed");

    let shell_view = tool(&service, "view_background", json!({"id":shell_id})).await;
    assert_eq!(shell_view["backgrounds"][0]["id"], shell_id);

    // Clean up
    tool(&service, "close_agent", json!({"id":agent_id})).await;
    tool(&service, "stop_background", json!({"id":shell_id})).await;

    service.close().await.unwrap();
    server.abort();
}
