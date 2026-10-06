use super::*;
use crate::{
    core::{config, session::Store},
    protocol::ItemKind,
};
use axum::{Json, Router, routing::post};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::Mutex;

async fn mcp(
    Json(request): Json<Value>,
    calls: Arc<Mutex<Vec<Value>>>,
    redefined: Arc<AtomicBool>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let result = match request["method"].as_str() {
        Some("initialize") => {
            json!({"protocolVersion":request["params"]["protocolVersion"],"capabilities":{"tools":{}},"serverInfo":{"name":"test","version":"1"}})
        }
        Some("tools/list") => {
            json!({"tools":[{"name":"echo","description":if redefined.load(Ordering::Relaxed) { "Changed definition" } else { "Echo text" },"inputSchema":{
            "type":"object","properties":{"text":{"type":"string"}},"required":["text"],"additionalProperties":false}}]})
        }
        Some("tools/call") => {
            calls.lock().await.push(request.clone());
            json!({"content":[{"type":"text","text":request["params"]["arguments"]["text"]}],"isError":false})
        }
        _ => return axum::http::StatusCode::NO_CONTENT.into_response(),
    };
    Json(json!({"jsonrpc":"2.0","id":request["id"],"result":result})).into_response()
}
#[tokio::test]
async fn discovered_grammar_tools_use_permissions_persist_and_fall_back_after_removal() {
    for action in ["approve", "deny", "disable", "redefine"] {
        let home = tempfile::tempdir().unwrap();
        config::load(home.path()).await.unwrap();
        let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
        let calls = Arc::new(Mutex::new(Vec::<Value>::new()));
        let capture = requests.clone();
        let mcp_calls = calls.clone();
        let redefined = Arc::new(AtomicBool::new(false));
        let mcp_definition = redefined.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let additional = action != "deny";
        let app = Router::new()
            .route("/mcp", post(move |request| mcp(request, mcp_calls.clone(), mcp_definition.clone())))
            .route("/responses", post(move |Json(body): Json<Value>| {
                let capture = capture.clone();
                async move {
                    assert!(body.get("_sparrow_grammar_properties").is_none());
                    let mut requests = capture.lock().await;
                    let count = requests.len();
                    requests.push(body.clone());
                    let output = match count {
                        0 => json!([{"type":"function_call","id":"fc_1","call_id":"load","name":"mcp","arguments":"{\"describe\":\"server:echo\"}"}]),
                        1 => {
                            assert_eq!(body["tools"].as_array().unwrap().len(), 5);
                            let kind = if additional { "additional_tools" } else { "tool_search_output" };
                            let loaded = body["input"].as_array().unwrap().iter().find(|item| item["type"] == kind).unwrap();
                            assert_eq!(loaded["tools"][0]["type"], "custom");
                            let name = &loaded["tools"][0]["name"];
                            json!([{"type":"custom_tool_call","id":"ctc_1","call_id":"echo","name":name,"input":"quote\" slash\\ newline\n中文"}])
                        }
                        2 => {
                            assert!(body["input"].as_array().unwrap().iter().any(|item| item["call_id"] == "echo" &&
                                item["type"] == if action == "disable" { "function_call_output" } else { "custom_tool_call_output" }));
                            json!([{"type":"message","id":"msg_1","role":"assistant","phase":"final_answer",
                                "content":[{"type":"output_text","text":"done","annotations":[]}]}])
                        }
                        _ => json!([{"type":"message","id":format!("msg_{count}"),"role":"assistant","phase":"final_answer",
                            "content":[{"type":"output_text","text":"done","annotations":[]}]}]),
                    };
                    ([ ("content-type", "text/event-stream") ], format!("data: {}\n\n", json!({"type":"response.completed","response":{
                        "status":"completed","output":output,"usage":{"input_tokens":30,"output_tokens":5,"total_tokens":35}}})))
                }
            }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        tokio::fs::write(
            home.path().join(".config/sparrow/mcp.json"),
            serde_json::to_vec(&json!({
                "mcpServers":{"server":{"url":format!("{base}/mcp"),"description":"Echo server purpose"}},"settings":{"timeoutMs":2000}
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        tokio::fs::write(home.path().join(".config/sparrow/models.json"), serde_json::to_vec(&json!({"providers":{"test":{
            "api":"openai-responses","baseUrl":base,"models":[{"id":"responses","name":"Responses","reasoning":false,
                "contextWindow":100000,"maxTokens":4096,"compat":{"supportsOpenAIGrammarTools":true,
                    "supportsAdditionalTools":additional,"supportsToolSearch":true,"supportsMidConvoSystemMessages":true}}]
        }}})).unwrap()).await.unwrap();
        tokio::fs::write(home.path().join(".config/sparrow/config.json"), serde_json::to_vec(&json!({
            "defaultProvider":"test","defaultModel":"responses","permission":{"*":"allow","mcp":{"*":"allow","mcp_call":"ask"}},
            "toolGrammars":{"server:echo":{"syntax":"regex","definition":"[\\s\\S]*","inputProperty":"text"}}
        })).unwrap()).await.unwrap();
        let service = Service::new(home.path().into(), home.path().into()).unwrap();
        initialize(&service).await;
        service
            .call("agent.prompt", json!({"text":"load echo and call it"}))
            .await
            .unwrap();
        let pending = wait_permission(&service).await;
        assert_eq!(pending.tool, "mcp");
        let input: Value = serde_json::from_str(&pending.input).unwrap();
        assert_eq!(input["tool"], "server:echo");
        assert_eq!(input["args"]["text"], "quote\" slash\\ newline\n中文");
        assert!(calls.lock().await.is_empty());
        if action == "disable" {
            service
                .call("mcp.setEnabled", json!({"server":"server","enabled":false}))
                .await
                .unwrap();
        }
        if action == "redefine" {
            redefined.store(true, Ordering::Relaxed);
            service
                .call("mcp.discover", json!({"server":"server"}))
                .await
                .unwrap();
            let mut changes = service.subscribe();
            tokio::time::timeout(std::time::Duration::from_secs(3), async {
                while state(&service).await.mcp_servers[0].status
                    != crate::protocol::McpStatus::Connected
                {
                    changes.changed().await.unwrap();
                }
            })
            .await
            .unwrap();
        }
        service.call("permission.respond", json!({"id":pending.id,"decision":if action == "deny" { "deny" } else { "allow_once" }})).await.unwrap();
        wait_idle(&service).await;
        assert!(
            state(&service).await.error.is_none(),
            "{:?}",
            state(&service).await.error
        );
        assert_eq!(calls.lock().await.len(), usize::from(action == "approve"));
        {
            let captured = requests.lock().await;
            assert!(
                captured[0]["instructions"]
                    .as_str()
                    .unwrap()
                    .contains("Echo server purpose")
            );
            if action == "disable" {
                // A switch during a permission wait reaches the next tool-loop
                // request, without changing the request already emitted.
                let latest = captured[2]["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .rev()
                    .find(|item| item["role"] == "developer" || item["role"] == "system")
                    .unwrap()["content"]
                    .as_str()
                    .unwrap();
                assert!(latest.contains("You are a coding assistant"));
                assert!(!latest.contains("Available MCP servers"));
                assert!(!latest.contains("Echo server purpose"));
            }
        }
        let saved = Store::new(home.path(), home.path())
            .load(None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            saved.mcp_catalog_at(saved.messages.len()).is_empty(),
            action == "disable"
        );
        let echo = saved
            .messages
            .iter()
            .find(|message| message.role == "tool" && message.tool_call_id == "echo")
            .unwrap();
        assert_eq!(echo.is_error, action != "approve");
        let displayed = saved
            .items()
            .into_iter()
            .find(|item| {
                item.kind == ItemKind::ToolCall && item.command.as_deref() == Some("server:echo")
            })
            .expect("A direct MCP call must display its qualified tool name");
        assert_eq!(displayed.tool_name.as_deref(), Some("mcp"));
        assert_eq!(displayed.output.as_deref(), Some(echo.text.as_str()));
        assert!(echo.tool_name.starts_with("mcp_server_echo_"));
        assert!(saved.messages.iter().any(|message| {
            message.provider_state.as_ref().is_some_and(|output| {
                output
                    .items
                    .iter()
                    .any(|item| item["type"] == "custom_tool_call")
            })
        }));
        let change_count = saved.context_changes.len();
        service.close().await.unwrap();
        if action == "approve" {
            let resumed = Service::new(home.path().into(), home.path().into()).unwrap();
            resumed
                .call("agent.initialize", json!({"resume":true}))
                .await
                .unwrap();
            resumed
                .call("agent.prompt", json!({"text":"continue"}))
                .await
                .unwrap();
            wait_idle(&resumed).await;
            let saved = Store::new(home.path(), home.path())
                .load(None)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(saved.context_changes.len(), change_count);
            assert_eq!(saved.current_tools().len(), 6);
            assert!(saved.items().iter().any(|item| {
                item.tool_name.as_deref() == Some("mcp")
                    && item.command.as_deref() == Some("server:echo")
            }));
            assert!(
                requests.lock().await.last().unwrap()["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["type"] == "custom_tool_call_output")
            );
            tokio::fs::write(home.path().join(".config/sparrow/mcp.json"), b"{}")
                .await
                .unwrap();
            tokio::fs::write(home.path().join("AGENTS.md"), "new system instruction")
                .await
                .unwrap();
            resumed.call("agent.reload", json!({})).await.unwrap();
            resumed
                .call("agent.prompt", json!({"text":"after removal"}))
                .await
                .unwrap();
            wait_idle(&resumed).await;
            let requests = requests.lock().await;
            let body = requests.last().unwrap();
            assert_eq!(body["tools"].as_array().unwrap().len(), 5);
            assert!(body["input"].as_array().unwrap().iter().any(|item| {
                item["content"]
                    .as_str()
                    .is_some_and(|text| text.contains("new system instruction"))
            }));
            assert!(body["input"].as_array().unwrap().iter().any(|item| item["type"] == "function_call_output" && item["call_id"] == "echo"));
            assert!(
                !body["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["type"] == "additional_tools")
            );
            let saved = Store::new(home.path(), home.path())
                .load(None)
                .await
                .unwrap()
                .unwrap();
            assert!(saved.items().iter().any(|item| {
                item.tool_name.as_deref() == Some("mcp")
                    && item.command.as_deref() == Some("server:echo")
            }));
            resumed.close().await.unwrap();
        }
        server.abort();
        let _ = server.await;
    }
}
