use super::*;
use std::sync::atomic::AtomicUsize;

#[tokio::test]
async fn only_selected_tools_are_exposed_and_refresh_tracks_changes() {
    let home = tempfile::tempdir().unwrap();
    tokio::fs::create_dir_all(home.path().join(".config/sparrow"))
        .await
        .unwrap();
    let phase = Arc::new(AtomicUsize::new(0));
    let requests = Arc::new(AtomicUsize::new(0));
    let current = phase.clone();
    let received = requests.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let app = axum::Router::new().route("/mcp", axum::routing::post(move |axum::Json(request): axum::Json<Value>| {
        let current = current.clone();
        let received = received.clone();
        async move {
            use axum::response::IntoResponse;
            received.fetch_add(1, Ordering::Relaxed);
            let result = match request["method"].as_str() {
                Some("initialize") => json!({"protocolVersion":request["params"]["protocolVersion"],"capabilities":{"tools":{}},"serverInfo":{"name":"test","version":"1"}}),
                Some("tools/list") => if current.load(Ordering::Relaxed) == 2 { json!({"tools":[]}) } else { json!({"tools":[
                    {"name":"echo","description":if current.load(Ordering::Relaxed) == 0 { "old" } else { "new" },"inputSchema":if current.load(Ordering::Relaxed) == 3 { json!({"$ref":"file:///private/schema.json"}) } else { json!({"type":"object","properties":{"text":{"type":"string"}},"required":["text"]}) }},
                    {"name":"other","inputSchema":{"type":"object"}}
                ]}) },
                _ => return axum::http::StatusCode::NO_CONTENT.into_response(),
            };
            axum::Json(json!({"jsonrpc":"2.0","id":request["id"],"result":result})).into_response()
        }
    }));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let path = home.path().join(".config/sparrow/mcp.json");
    tokio::fs::write(
        &path,
        serde_json::to_vec(
            &json!({"mcpServers":{"server":{"url":url}},"settings":{"timeoutMs":2000}}),
        )
        .unwrap(),
    )
    .await
    .unwrap();
    let manager = Manager::load(home.path(), home.path(), watch::channel(0).0)
        .await
        .unwrap();
    manager
        .execute(json!({"connect":"server"}), &CancellationToken::new())
        .await
        .unwrap();
    assert!(manager.declarations().is_empty());
    manager
        .execute(
            json!({"search":"echo","limit":1}),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let initial = manager.declarations();
    assert_eq!(initial.len(), 1);
    let (_, call) = manager
        .resolve_call(&initial[0].name, &json!({"text":"hello"}))
        .unwrap();
    assert_eq!(call, json!({"tool":"server:echo","args":{"text":"hello"}}));
    assert!(
        manager
            .resolve_call(&initial[0].name, &json!({"text":1}))
            .is_err()
    );
    let count = requests.load(Ordering::Relaxed);
    let restored = Manager::load(home.path(), home.path(), watch::channel(0).0)
        .await
        .unwrap();
    restored.restore_declarations(&initial).unwrap();
    assert_eq!(restored.declarations(), initial);
    assert_eq!(restored.snapshots()[0].status, McpStatus::NotConnected);
    assert_eq!(requests.load(Ordering::Relaxed), count);
    phase.store(1, Ordering::Relaxed);
    manager
        .execute(json!({"describe":"server:echo"}), &CancellationToken::new())
        .await
        .unwrap();
    let changed = manager.declarations();
    assert_eq!(changed[0].name, initial[0].name);
    assert_ne!(changed[0], initial[0]);
    let error = restored
        .execute_checked(
            json!({"tool":"server:echo","args":{"text":"hello"}}),
            &CancellationToken::new(),
            Some(&initial[0]),
        )
        .await
        .err()
        .expect("Reconnecting must reject a changed declaration");
    assert!(
        error
            .to_string()
            .contains("declaration changed on reconnect")
    );
    phase.store(3, Ordering::Relaxed);
    assert!(
        manager
            .execute(json!({"describe":"server:echo"}), &CancellationToken::new())
            .await
            .is_err()
    );
    assert!(manager.declarations().is_empty());
    phase.store(2, Ordering::Relaxed);
    manager
        .execute(json!({"server":"server"}), &CancellationToken::new())
        .await
        .unwrap();
    assert!(manager.declarations().is_empty());
    assert!(
        manager
            .resolve_call(&initial[0].name, &json!({"text":"hello"}))
            .is_err()
    );
    // A different endpoint must not inherit the saved declarations of another server.
    tokio::fs::write(
        &path,
        serde_json::to_vec(&json!({"mcpServers":{"server":{"url":"http://localhost:1/changed"}}}))
            .unwrap(),
    )
    .await
    .unwrap();
    let different = Manager::load(home.path(), home.path(), watch::channel(0).0)
        .await
        .unwrap();
    different.restore_declarations(&initial).unwrap();
    assert!(different.declarations().is_empty());
    manager.close().await;
    restored.close().await;
    different.close().await;
    server.abort();
    let _ = server.await;
}

#[test]
fn input_schemas_cannot_resolve_http_or_file_references() {
    assert!(validate_tool_arguments(&json!({}), &json!({})).is_ok());
    assert!(input_validator(&json!({"type":"string"})).is_err());
    let local = json!({"type":"object","properties":{"text":{"$ref":"#/$defs/text"}},"$defs":{"text":{"type":"string"}}});
    assert!(validate_tool_arguments(&local, &json!({"text":"hello"})).is_ok());
    assert!(validate_tool_arguments(&local, &json!({"text":1})).is_err());
    for schema in [
        json!({"$ref":"https://example.invalid/private"}),
        json!({"$ref":"file:///etc/passwd"}),
    ] {
        let error = validate_tool_arguments(&schema, &json!({}))
            .unwrap_err()
            .to_string();
        assert_eq!(error, "Unsupported MCP input schema");
    }
}
#[test]
fn duplicate_or_empty_names_cannot_enter_the_mcp_catalog() {
    let tool: Tool =
        serde_json::from_value(json!({"name":"echo","inputSchema":{"type":"object"}})).unwrap();
    assert!(validate_tool_names(std::slice::from_ref(&tool)).is_ok());
    assert!(validate_tool_names(&[tool.clone(), tool]).is_err());
    let tool: Tool = serde_json::from_value(json!({"name":"","inputSchema":{}})).unwrap();
    assert!(validate_tool_names(&[tool]).is_err());
}
