use super::*;
use crate::core::{config, session::Store};
use axum::{Json, Router, response::IntoResponse, routing::post};
use std::sync::Arc;
use tokio::sync::Mutex;

#[tokio::test]
async fn invalid_tool_names_return_feedback_and_continue_without_a_retry_limit() {
    for mode in ["approve", "deny", "repeat"] {
        let correction_turn = if mode == "repeat" { 6 } else { 2 };
        let home = crate::core::test_support::configured_home();
        config::load(home.path()).await.unwrap();
        let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
        let calls = Arc::new(Mutex::new(Vec::<Value>::new()));
        let capture = requests.clone();
        let mcp_calls = calls.clone();
        let marker = home.path().join("must-not-exist");
        let write_args = json!({"path":marker,"content":"must not execute"}).to_string();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route("/mcp", post(move |Json(request): Json<Value>| {
                let calls = mcp_calls.clone();
                async move {
                    let result = match request["method"].as_str() {
                        Some("initialize") => json!({
                            "protocolVersion":request["params"]["protocolVersion"],
                            "capabilities":{"tools":{}},"serverInfo":{"name":"test","version":"1"}
                        }),
                        Some("tools/list") => json!({"tools":[{
                            "name":"web_url_read","inputSchema":{"type":"object"}
                        }]}),
                        Some("tools/call") => {
                            calls.lock().await.push(request.clone());
                            json!({"content":[{"type":"text","text":"read result"}],"isError":false})
                        }
                        _ => return axum::http::StatusCode::NO_CONTENT.into_response(),
                    };
                    Json(json!({"jsonrpc":"2.0","id":request["id"],"result":result})).into_response()
                }
            }))
            .route("/responses", post(move |Json(body): Json<Value>| {
                let requests = capture.clone();
                let write_args = write_args.clone();
                async move {
                    let mut requests = requests.lock().await;
                    let count = requests.len();
                    requests.push(body.clone());
                    let output = if count == 0 {
                        json!([{"type":"function_call","id":"load_fc","call_id":"load",
                            "name":"mcp","arguments":"{\"describe\":\"searxng:web_url_read\"}"}])
                    } else {
                        let allowed = body["tools"].as_array().unwrap().iter()
                            .find_map(|tool| tool["name"].as_str().filter(|name| name.starts_with("mcp_searxng_web_url_read_")))
                            .unwrap();
                        assert_eq!(allowed, "mcp_searxng_web_url_read_773e5d68e28cf9f6c339");
                        let wrong = allowed.replacen("mcp_searxng_", "mcp_searxng_searxng_", 1);
                        if (2..=correction_turn).contains(&count) {
                            let previous = format!("wrong_{}", count - 1);
                            let feedback = body["input"].as_array().unwrap().iter()
                                .find(|item| item["type"] == "function_call_output" && item["call_id"] == previous)
                                .unwrap()["output"].as_str().unwrap();
                            assert!(feedback.contains("Unknown or unadvertised tool"));
                            assert!(feedback.contains(allowed));
                            let sibling = body["input"].as_array().unwrap().iter()
                                .find(|item| item["type"] == "function_call_output" && item["call_id"] == format!("write_{}", count - 1))
                                .unwrap()["output"].as_str().unwrap();
                            assert!(sibling.contains("not executed"));
                            let unknown = body["input"].as_array().unwrap().iter()
                                .find(|item| item["type"] == "function_call_output" && item["call_id"] == format!("unknown_{}", count - 1))
                                .unwrap()["output"].as_str().unwrap();
                            assert!(unknown.contains("Unknown or unadvertised tool `not_a_tool`"));
                            assert!(unknown.contains(allowed));
                        }
                        if count < correction_turn {
                            json!([
                                {"type":"function_call","id":format!("write_fc_{count}"),"call_id":format!("write_{count}"),
                                    "name":"write","arguments":write_args},
                                {"type":"function_call","id":format!("wrong_fc_{count}"),"call_id":format!("wrong_{count}"),
                                    "name":wrong,"arguments":"{}"},
                                {"type":"function_call","id":format!("unknown_fc_{count}"),"call_id":format!("unknown_{count}"),
                                    "name":"not_a_tool","arguments":"{}"}
                            ])
                        } else if count == correction_turn {
                            json!([{"type":"function_call","id":"correct_fc","call_id":"correct",
                                "name":allowed,"arguments":"{}"}])
                        } else {
                            json!([{"type":"message","id":"answer","role":"assistant",
                                "content":[{"type":"output_text","text":"done","annotations":[]}]}])
                        }
                    };
                    ([("content-type", "text/event-stream")], format!("data: {}\n\n", json!({
                        "type":"response.completed","response":{"status":"completed","output":output,
                        "usage":{"input_tokens":30,"output_tokens":5,"total_tokens":35}}
                    })))
                }
            }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        tokio::fs::write(
            home.path().join(".config/sparrow/mcp.json"),
            serde_json::to_vec(&json!({
                "mcpServers":{"searxng":{"url":format!("{base}/mcp")}},"settings":{"timeoutMs":2000}
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        tokio::fs::write(home.path().join(".config/sparrow/models.json"), serde_json::to_vec(&json!({
            "providers":{"test":{"api":"openai-responses","baseUrl":base,"models":[{
                "id":"responses","name":"Responses","reasoning":false,"contextWindow":100000,"maxTokens":4096
            }]}}
        })).unwrap()).await.unwrap();
        tokio::fs::write(
            home.path().join(".config/sparrow/config.json"),
            serde_json::to_vec(&json!({
                "defaultModel":"test/responses/off",
                "permission":{"*":"allow","mcp":{"*":"allow","mcp_call":"ask"}}
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        let service = Service::new(home.path().into(), home.path().into()).unwrap();
        initialize(&service).await;
        service
            .call("agent.prompt", json!({"text":"read URL"}))
            .await
            .unwrap();
        let pending = wait_permission(&service).await;
        assert_eq!(pending.tool, "mcp");
        assert!(calls.lock().await.is_empty());
        assert!(!marker.exists());
        service
            .call(
                "permission.respond",
                json!({
                    "id":pending.id,"decision":if mode == "deny" { "deny" } else { "allow_once" }
                }),
            )
            .await
            .unwrap();
        wait_idle(&service).await;
        let snapshot = state(&service).await;
        assert!(snapshot.error.is_none(), "{:?}", snapshot.error);
        assert_eq!(requests.lock().await.len(), correction_turn + 2);
        assert_eq!(calls.lock().await.len(), usize::from(mode != "deny"));
        assert!(!marker.exists());
        let saved = Store::new(home.path(), home.path())
            .load(None)
            .await
            .unwrap()
            .unwrap();
        let feedback = saved
            .messages
            .iter()
            .find(|message| message.tool_call_id == "wrong_1")
            .unwrap();
        assert!(feedback.is_error);
        assert!(feedback.finished_at.is_some());
        assert!(
            feedback
                .text
                .contains("mcp_searxng_web_url_read_773e5d68e28cf9f6c339")
        );
        assert!(
            saved
                .messages
                .iter()
                .find(|message| message.tool_call_id == "write_1")
                .unwrap()
                .is_error
        );
        for turn in 1..correction_turn {
            for prefix in ["wrong", "unknown", "write"] {
                let result = saved
                    .messages
                    .iter()
                    .find(|message| {
                        message.role == "tool" && message.tool_call_id == format!("{prefix}_{turn}")
                    })
                    .unwrap();
                assert!(result.is_error);
                assert!(result.finished_at.is_some());
            }
        }
        assert!(
            saved
                .messages
                .iter()
                .any(|message| { message.role == "assistant" && message.text == "done" })
        );
        service.close().await.unwrap();
        if mode == "approve" {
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
            assert!(state(&resumed).await.error.is_none());
            let captured = requests.lock().await;
            assert_eq!(captured.len(), 5);
            let input = captured.last().unwrap()["input"].as_array().unwrap();
            for id in ["wrong_1", "unknown_1", "write_1", "correct"] {
                assert!(input.iter().any(|item| {
                    item["type"] == "function_call_output" && item["call_id"] == id
                }));
            }
            assert_eq!(calls.lock().await.len(), 1, "Resume must not replay tools");
            resumed.close().await.unwrap();
        }
        server.abort();
        let _ = server.await;
    }
}
