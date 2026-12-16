use super::*;
use crate::core::{config, session::Store};
use axum::{Json, Router, response::IntoResponse, routing::post};
use base64::Engine;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[tokio::test]
async fn responses_tool_loop_resizes_new_images_and_never_executes_incomplete_calls() {
    for (incomplete, auto_resize, empty_final_output) in [
        (false, true, false),
        (false, false, false),
        (true, true, false),
        (false, true, true),
        (true, true, true),
    ] {
        let home = crate::core::test_support::configured_home();
        config::load(home.path()).await.unwrap();
        let mut image = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(80, 40)
            .write_to(&mut image, image::ImageFormat::Png)
            .unwrap();
        let encoded = base64::engine::general_purpose::STANDARD.encode(image.into_inner());
        let requests = Arc::new(tokio::sync::Mutex::new(Vec::<Value>::new()));
        let captured = requests.clone();
        let count = Arc::new(AtomicUsize::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route(
                "/mcp",
                post(move |Json(request): Json<Value>| {
                    let encoded = encoded.clone();
                    async move {
                        let result = match request["method"].as_str() {
                            Some("initialize") => json!({
                                "protocolVersion":request["params"]["protocolVersion"],
                                "capabilities":{"tools":{}},
                                "serverInfo":{"name":"images","version":"1"}
                            }),
                            Some("tools/list") => json!({"tools":[{
                                "name":"image","inputSchema":{"type":"object"}
                            }]}),
                            Some("tools/call") => json!({"content":[
                                {"type":"text","text":"image result"},
                                {"type":"image","mimeType":"image/png","data":encoded},
                            ],"isError":false}),
                            _ => return axum::http::StatusCode::NO_CONTENT.into_response(),
                        };
                        Json(json!({"jsonrpc":"2.0","id":request["id"],"result":result}))
                            .into_response()
                    }
                }),
            )
            .route(
                "/responses",
                post(move |Json(body): Json<Value>| {
                    let captured = captured.clone();
                    let count = count.clone();
                    async move {
                        captured.lock().await.push(body);
                        let first = count.fetch_add(1, Ordering::Relaxed) == 0;
                        let output = if first {
                            json!([
                                {"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"reasoning-signature"},
                                {"type":"function_call","id":"fc_1","call_id":"call_1","name":"mcp",
                                    "arguments":"{\"tool\":\"images:image\",\"args\":{}}"}
                            ])
                        } else {
                            json!([{"type":"message","role":"assistant","id":"msg_1","phase":"final_answer",
                                "content":[{"type":"output_text","text":"done","annotations":[]}]}])
                        };
                        let mut stream = String::new();
                        if empty_final_output {
                            for (index, item) in output.as_array().unwrap().iter().enumerate() {
                                stream.push_str(&format!("data: {}\n\n", json!({
                                    "type":"response.output_item.done","output_index":index,"item":item
                                })));
                            }
                        }
                        let response = json!({"status":if incomplete { "incomplete" } else { "completed" },
                            "error":null,"incomplete_details":if incomplete { json!({"reason":"max_output_tokens"}) } else { Value::Null },
                            "output":if empty_final_output { json!([]) } else { output },
                            "usage":{"input_tokens":20,"output_tokens":3,"total_tokens":23}});
                        stream.push_str(&format!("data: {}\n\n", json!({"type":"response.completed","response":response})));
                        ( [ ("content-type", "text/event-stream") ], stream )
                    }
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let directory = home.path().join(".config/sparrow");
        tokio::fs::create_dir_all(&directory).await.unwrap();
        tokio::fs::write(
            directory.join("mcp.json"),
            serde_json::to_vec(&json!({
                "mcpServers":{"images":{"url":format!("{base_url}/mcp")}},
                "settings":{"timeoutMs":5000}
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        tokio::fs::write(directory.join("models.json"), serde_json::to_vec(&json!({"providers":{
            "test":{"api":"openai-responses","baseUrl":base_url,"models":[{
                "id":"responses","name":"Responses","reasoning":true,"contextWindow":100000,"maxTokens":4096,
                "input":["text","image"],"inputLimits":{"images":{"resize":{"maxWidth":10,"maxHeight":10}}}
            }]}
        }})).unwrap()).await.unwrap();
        tokio::fs::write(
            directory.join("config.json"),
            serde_json::to_vec(&json!({
                "defaultModel":"test/responses/off",
                "images":{"autoResize":auto_resize}
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        let service = Service::new(home.path().into(), home.path().into()).unwrap();
        initialize(&service).await;
        service
            .call("agent.prompt", json!({"text":"fetch an image"}))
            .await
            .unwrap();
        wait_idle(&service).await;
        let saved = Store::new(home.path(), home.path())
            .load(None)
            .await
            .unwrap()
            .unwrap();
        let requests = requests.lock().await;
        if incomplete {
            assert_eq!(requests.len(), 1);
            assert!(state(&service).await.error.is_some());
            // Loading repairs unexecuted intentions with synthetic error results.
            assert!(
                saved
                    .messages
                    .iter()
                    .filter(|message| message.role == "tool")
                    .all(|message| message.is_error && message.images.is_empty())
            );
        } else {
            assert_eq!(requests.len(), 2);
            assert!(state(&service).await.error.is_none());
            assert_eq!(
                saved
                    .messages
                    .last()
                    .unwrap()
                    .provider_state
                    .as_ref()
                    .unwrap()
                    .items
                    .len(),
                1
            );
            assert!(
                requests[1]["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["encrypted_content"] == "reasoning-signature")
            );
            assert!(
                requests[1]["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["type"] == "function_call_output"
                        && item["call_id"] == "call_1")
            );
            let tool = saved
                .messages
                .iter()
                .find(|message| message.role == "tool")
                .unwrap();
            assert!(!tool.is_error);
            assert_eq!(tool.images.len(), 1);
            let output = requests[1]["input"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["type"] == "function_call_output")
                .unwrap();
            assert_eq!(output["output"][0]["text"], tool.text);
            assert_eq!(output["output"][1]["type"], "input_image");
            assert_eq!(
                output["output"][1]["image_url"], tool.images[0]["image_url"]["url"],
                "the MCP result sent to the model must carry the image payload"
            );
            let data = tool.images[0]["image_url"]["url"]
                .as_str()
                .unwrap()
                .split_once(";base64,")
                .unwrap()
                .1;
            let image = image::load_from_memory(
                &base64::engine::general_purpose::STANDARD
                    .decode(data)
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(
                (image.width(), image.height()),
                if auto_resize { (10, 5) } else { (80, 40) }
            );
            assert_eq!(tool.text.contains("displayed at 10x5"), auto_resize);
            assert_eq!(saved.messages.last().unwrap().text, "done");
            assert_eq!(saved.messages.last().unwrap().tokens, Some(23));
        }
        service.close().await.unwrap();
        server.abort();
        let _ = server.await;
    }
}
