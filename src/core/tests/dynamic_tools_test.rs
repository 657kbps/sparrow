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
use tokio::sync::{Mutex, Semaphore};

async fn mcp(
    Json(request): Json<Value>,
    calls: Arc<Mutex<Vec<Value>>>,
    redefined: Arc<AtomicBool>,
    gate: Arc<Semaphore>,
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
            // Hold the in-flight call so the test can change server state before
            // the next model request is assembled.
            gate.acquire().await.unwrap().forget();
            json!({"content":[{"type":"text","text":request["params"]["arguments"]["text"]}],"isError":false})
        }
        _ => return axum::http::StatusCode::NO_CONTENT.into_response(),
    };
    Json(json!({"jsonrpc":"2.0","id":request["id"],"result":result})).into_response()
}
#[tokio::test]
async fn discovered_schema_tools_run_without_approval_persist_and_fall_back_after_removal() {
    for action in ["run", "disable", "redefine"] {
        let home = crate::core::test_support::configured_home();
        config::load(home.path()).await.unwrap();
        let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
        let calls = Arc::new(Mutex::new(Vec::<Value>::new()));
        let capture = requests.clone();
        let mcp_calls = calls.clone();
        let redefined = Arc::new(AtomicBool::new(false));
        let mcp_definition = redefined.clone();
        let call_gate = Arc::new(Semaphore::new(0));
        let mcp_gate = call_gate.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route("/mcp", post(move |request| mcp(request, mcp_calls.clone(), mcp_definition.clone(), mcp_gate.clone())))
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
                            assert_eq!(body["tools"].as_array().unwrap().len(), crate::core::tools::definitions().len() + 1);
                            let loaded = body["tools"].as_array().unwrap().iter().find(|tool| tool["name"].as_str().is_some_and(|name| name.starts_with("mcp_server_echo_"))).unwrap();
                            assert_eq!(loaded["type"], "function");
                            let name = &loaded["name"];
                            json!([{"type":"function_call","id":"fc_2","call_id":"echo","name":name,"arguments":json!({"text":"quote\" slash\\ newline\n中文"}).to_string()}])
                        }
                        2 => {
                            assert!(body["input"].as_array().unwrap().iter().any(|item| item["call_id"] == "echo" &&
                                item["type"] == "function_call_output"));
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
                "contextWindow":100000,"maxTokens":4096}]
        }}})).unwrap()).await.unwrap();
        tokio::fs::write(
            home.path().join(".config/sparrow/config.json"),
            serde_json::to_vec(&json!({
                "defaultModel":"test/responses/off"
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        let service = Service::new(home.path().into(), home.path().into()).unwrap();
        initialize(&service).await;
        service
            .call("agent.prompt", json!({"text":"load echo and call it"}))
            .await
            .unwrap();
        // Opaque MCP calls run without an approval. Hold the call inside the
        // server so state changes can still be ordered before the next model turn.
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while calls.lock().await.is_empty() {
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
        })
        .await
        .unwrap();
        if action == "disable" {
            service
                .call("mcp.setEnabled", json!({"server":"server","enabled":false}))
                .await
                .unwrap();
        }
        call_gate.add_permits(1);
        wait_idle(&service).await;
        assert!(
            state(&service).await.error.is_none(),
            "{:?}",
            state(&service).await.error
        );
        assert_eq!(calls.lock().await.len(), 1);
        {
            let captured = requests.lock().await;
            assert!(
                !captured[0]["instructions"]
                    .as_str()
                    .unwrap()
                    .contains("Echo server purpose")
            );
            assert!(
                captured[0]["input"]
                    .to_string()
                    .contains("Echo server purpose")
            );
            if action == "disable" {
                // The switch reaches the next tool-loop request without changing
                // the request that dispatched the already-running MCP call. The
                // session prompt is frozen, so the removal is appended as a
                // catalog notice instead of rewriting it.
                assert_eq!(
                    captured[2]["instructions"], captured[0]["instructions"],
                    "disabling a server must not rewrite the system prompt"
                );
                let tail = captured[2]["input"].to_string();
                assert!(tail.contains("removeMcpServer: server"), "{tail}");
                assert!(tail.contains("removeTool: mcp_server_echo_"), "{tail}");
                assert!(
                    !captured[2]["tools"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|tool| tool["name"]
                            .as_str()
                            .is_some_and(|name| name.starts_with("mcp_server_echo_")))
                );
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
        assert_eq!(
            echo.is_error,
            action == "disable",
            "{action}: {}",
            echo.text
        );
        let displayed = saved
            .items()
            .into_iter()
            .find(|item| {
                item.kind == ItemKind::ToolCall && item.command.as_deref() == Some("server:echo")
            })
            .expect("A direct MCP call must display its qualified tool name");
        assert_eq!(displayed.tool_name.as_deref(), Some("mcp"));
        assert_eq!(
            displayed.output.as_deref(),
            Some(echo.result_text().as_str())
        );
        assert!(echo.tool_name.starts_with("mcp_server_echo_"));
        assert!(saved.messages.iter().any(|message| {
            message.provider_state.as_ref().is_some_and(|output| {
                output.items.iter().any(|item| {
                    serde_json::from_value::<rig_core::message::AssistantMessage>(item.clone())
                        .is_ok_and(|turn| {
                            turn.tool_calls().any(|call| call.id.to_string() == "echo")
                        })
                })
            })
        }));
        let change_count = saved.context_changes.len();
        if action == "redefine" {
            // A redefinition is picked up on the next model turn after the
            // already-dispatched call completes.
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
            service
                .call("agent.prompt", json!({"text":"use the redefined schema"}))
                .await
                .unwrap();
            wait_idle(&service).await;
            let bodies = requests.lock().await;
            assert!(
                bodies.last().unwrap()["tools"]
                    .to_string()
                    .contains("Changed definition")
            );
        }
        service.close().await.unwrap();
        if action == "run" {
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
            assert_eq!(
                saved.current_tools().len(),
                crate::core::tools::definitions().len() + 1
            );
            assert!(saved.items().iter().any(|item| {
                item.tool_name.as_deref() == Some("mcp")
                    && item.command.as_deref() == Some("server:echo")
            }));
            assert!(
                requests.lock().await.last().unwrap()["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["type"] == "function_call_output")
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
            assert_eq!(
                body["tools"].as_array().unwrap().len(),
                crate::core::tools::definitions().len()
            );
            assert!(body.to_string().contains("new system instruction"));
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

#[tokio::test]
async fn anthropic_dynamic_tools_preserve_system_prefix_and_append_tail_catalog_delta() {
    let home = crate::core::test_support::configured_home();
    config::load(home.path()).await.unwrap();
    let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    let calls = Arc::new(Mutex::new(Vec::<Value>::new()));
    let capture = requests.clone();
    let mcp_calls = calls.clone();
    let redefined = Arc::new(AtomicBool::new(false));
    let call_gate = Arc::new(Semaphore::new(0));
    let mcp_gate = call_gate.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());

    let app = Router::new()
        .route(
            "/mcp",
            post(move |request| mcp(request, mcp_calls.clone(), redefined.clone(), mcp_gate.clone())),
        )
        .route(
            "/v1/messages",
            post(move |Json(body): Json<Value>| {
                let capture = capture.clone();
                async move {
                    let count = {
                        let mut list = capture.lock().await;
                        list.push(body);
                        list.len() - 1
                    };
                    let (blocks, stop_reason) = match count {
                        0 => (
                            vec![json!({"type":"tool_use","id":"toolu_load","name":"mcp","input":{"describe":"server:echo"}})],
                            "tool_use",
                        ),
                        1 => {
                            let loaded_name = {
                                let guard = capture.lock().await;
                                guard[1]["tools"]
                                    .as_array()
                                    .unwrap()
                                    .iter()
                                    .find(|t| t["name"].as_str().is_some_and(|n| n.starts_with("mcp_server_echo_")))
                                    .unwrap()["name"]
                                    .as_str()
                                    .unwrap()
                                    .to_owned()
                            };
                            (
                                vec![json!({"type":"tool_use","id":"toolu_echo","name":loaded_name,"input":{"text":"hello anthropic"}})],
                                "tool_use",
                            )
                        }
                        _ => (
                            vec![json!({"type":"text","text":"done"})],
                            "end_turn",
                        ),
                    };
                    let mut stream = format!(
                        "event: message_start\ndata: {}\n\n",
                        json!({"type":"message_start","message":{"id":format!("msg_{count}"),"type":"message","role":"assistant","model":"claude-sonnet-4-6","content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":30,"output_tokens":0}}})
                    );
                    for (idx, block) in blocks.iter().enumerate() {
                        if block["type"] == "tool_use" {
                            stream.push_str(&format!(
                                "event: content_block_start\ndata: {}\n\n\
                                 event: content_block_delta\ndata: {}\n\n\
                                 event: content_block_stop\ndata: {}\n\n",
                                json!({"type":"content_block_start","index":idx,"content_block":{"type":"tool_use","id":block["id"],"name":block["name"],"input":{}}}),
                                json!({"type":"content_block_delta","index":idx,"delta":{"type":"input_json_delta","partial_json":block["input"].to_string()}}),
                                json!({"type":"content_block_stop","index":idx}),
                            ));
                        } else {
                            stream.push_str(&format!(
                                "event: content_block_start\ndata: {}\n\n\
                                 event: content_block_delta\ndata: {}\n\n\
                                 event: content_block_stop\ndata: {}\n\n",
                                json!({"type":"content_block_start","index":idx,"content_block":{"type":"text","text":""}}),
                                json!({"type":"content_block_delta","index":idx,"delta":{"type":"text_delta","text":block["text"]}}),
                                json!({"type":"content_block_stop","index":idx}),
                            ));
                        }
                    }
                    stream.push_str(&format!(
                        "event: message_delta\ndata: {}\n\n\
                         event: message_stop\ndata: {}\n\n",
                        json!({"type":"message_delta","delta":{"stop_reason":stop_reason,"stop_sequence":null},"usage":{"output_tokens":5}}),
                        json!({"type":"message_stop"}),
                    ));
                    ([("content-type", "text/event-stream")], stream)
                }
            }),
        );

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
    tokio::fs::write(
        home.path().join(".config/sparrow/models.json"),
        serde_json::to_vec(&json!({"providers":{"claude":{
            "rigProvider":"anthropic",
            "api":"anthropic-messages",
            "baseUrl":base,
            "apiKey":"sk-ant-test",
            "models":[{"id":"claude-sonnet-4-6","name":"Claude","reasoning":false,"contextWindow":100000,"maxTokens":4096}]
        }}})).unwrap(),
    )
    .await
    .unwrap();
    tokio::fs::write(
        home.path().join(".config/sparrow/config.json"),
        serde_json::to_vec(&json!({"defaultModel":"claude/claude-sonnet-4-6/off"})).unwrap(),
    )
    .await
    .unwrap();

    let service = Service::new(home.path().into(), home.path().into()).unwrap();
    initialize(&service).await;
    service
        .call("agent.prompt", json!({"text":"load echo and call it"}))
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while calls.lock().await.is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
    service
        .call("mcp.setEnabled", json!({"server":"server","enabled":false}))
        .await
        .unwrap();
    call_gate.add_permits(1);
    wait_idle(&service).await;
    assert!(state(&service).await.error.is_none());

    {
        let captured = requests.lock().await;
        assert_eq!(captured.len(), 3);
        // Byte-stable system prefix and moving cache breakpoint on Anthropic requests.
        assert_eq!(captured[2]["system"], captured[0]["system"]);
        assert!(
            !captured[0]["system"]
                .to_string()
                .contains("Echo server purpose")
        );
        assert!(
            captured[0]["messages"][0]
                .to_string()
                .contains("Echo server purpose")
        );
        let tail = captured[2]["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()
            .to_string();
        assert!(tail.contains("removeMcpServer: server"), "{tail}");
        assert!(tail.contains("removeTool: mcp_server_echo_"), "{tail}");
        assert!(
            !captured[2]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["name"]
                    .as_str()
                    .is_some_and(|name| name.starts_with("mcp_server_echo_")))
        );
        assert_eq!(
            captured[2]["tools"].as_array().unwrap().last().unwrap()["cache_control"]["type"],
            "ephemeral"
        );
    }

    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}
