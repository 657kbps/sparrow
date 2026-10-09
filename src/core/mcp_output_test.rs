use super::*;
use crate::core::tools::OUTPUT_LIMIT;
use axum::response::IntoResponse;

struct Server(tokio::task::JoinHandle<()>);
impl Drop for Server {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[tokio::test]
async fn mcp_structured_results_stay_typed_when_small_and_are_bounded_when_large() {
    let home = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let app = axum::Router::new().route("/mcp", axum::routing::post(|axum::Json(request): axum::Json<Value>| async move {
        let result = match request["method"].as_str() {
            Some("initialize") => json!({"protocolVersion":request["params"]["protocolVersion"],"capabilities":{"tools":{}},"serverInfo":{"name":"test","version":"1"}}),
            Some("tools/list") => json!({"tools":[{"name":"result","inputSchema":{"type":"object","properties":{"large":{"type":"boolean"}}}}]}),
            Some("tools/call") => {
                let structured = if request["params"]["arguments"]["large"] == true {
                    json!({"large":"x".repeat(OUTPUT_LIMIT * 4)})
                } else {
                    json!({"answer":42})
                };
                json!({"content":[{"type":"text","text":"useful text"}],"structuredContent":structured,"isError":false})
            }
            _ => return axum::http::StatusCode::NO_CONTENT.into_response(),
        };
        axum::Json(json!({"jsonrpc":"2.0","id":request["id"],"result":result})).into_response()
    }));
    let _server = Server(tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    }));
    let directory = home.path().join(".config/sparrow");
    tokio::fs::create_dir_all(&directory).await.unwrap();
    tokio::fs::write(
        directory.join("mcp.json"),
        serde_json::to_vec(&json!({
            "mcpServers":{"server":{"url":url}},"settings":{"timeoutMs":2000}
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    let manager = Manager::load(home.path(), home.path(), watch::channel(0).0)
        .await
        .unwrap();
    for large in [false, true] {
        let output = manager
            .execute(
                json!({"tool":"server:result","args":{"large":large}}),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(!output.is_error);
        assert!(output.text.contains("useful text"));
        if large {
            assert!(output.structured.is_none());
            assert!(output.text.contains("Structured output omitted"));
            assert!(output.text.len() <= OUTPUT_LIMIT);
        } else {
            assert_eq!(output.structured, Some(json!({"answer":42})));
            assert_eq!(output.text, "useful text");
        }
    }
    manager.close().await;
}
