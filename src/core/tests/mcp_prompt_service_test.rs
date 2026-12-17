use super::*;
use crate::core::{mcp::PromptServer, session::Store};

async fn write_mcp(home: &std::path::Path, servers: Value) {
    tokio::fs::write(
        home.join(".config/sparrow/mcp.json"),
        serde_json::to_vec(&json!({"mcpServers":servers})).unwrap(),
    )
    .await
    .unwrap();
}

/// Drive one prompt and return the system prompt plus everything after it.
async fn send(service: &Service, mock: &MockState, text: &str) -> (String, String) {
    prompt_and_wait(service, text).await;
    let requests = mock.requests.lock().await;
    let body = requests.last().unwrap();
    let messages = body["messages"].as_array().unwrap();
    let system = message_text(&messages[0]["content"]);
    let tail = messages[1..]
        .iter()
        .map(|message| message_text(&message["content"]))
        .collect::<Vec<_>>()
        .join("\n");
    (system, tail)
}

async fn assert_no_connections(service: &Service) {
    assert!(
        state(service)
            .await
            .mcp_servers
            .iter()
            .all(|server| matches!(
                server.status,
                crate::protocol::McpStatus::NotConnected | crate::protocol::McpStatus::Disabled
            ))
    );
}

#[tokio::test]
async fn mcp_catalog_changes_append_notices_and_never_rewrite_the_session_prompt() {
    let (home, original, mock, server) = fixture("plain", json!({"*":"allow"})).await;
    original.close().await.unwrap();
    tokio::fs::write(home.path().join("AGENTS.md"), "Keep project instructions")
        .await
        .unwrap();
    write_mcp(home.path(), json!({
        "alpha":{"command":"must-not-start", "description":"Web search", "env":{"SECRET":"private-env"}},
        "hidden":{"url":"http://localhost:1/private-endpoint", "disabled":true}
    })).await;
    let service = Service::new(home.path().into(), home.path().into()).unwrap();
    initialize(&service).await;
    let (prompt, tail) = send(&service, &mock, "use available tools").await;
    assert!(prompt.contains("You are a coding assistant"));
    assert!(prompt.contains("Keep project instructions"), "{prompt}");
    for value in [
        "alpha",
        "Web search",
        "hidden",
        "private-env",
        "private-endpoint",
        "must-not-start",
    ] {
        assert!(!prompt.contains(value), "unexpected {value}: {prompt}");
    }
    assert!(tail.contains("## Available MCP servers"), "{tail}");
    for value in ["alpha", "Web search"] {
        assert!(tail.contains(value), "missing {value}: {tail}");
    }
    for value in [
        "hidden",
        "private-env",
        "private-endpoint",
        "must-not-start",
    ] {
        assert!(!tail.contains(value), "unexpected {value}: {tail}");
    }
    // A session that never changed its catalog carries no delta notice.
    assert!(!tail.contains("[Available MCP tools changed]"), "{tail}");
    assert_no_connections(&service).await;

    // Disabling a server mid-session appends a delta instead of rewriting the prompt.
    service
        .call("mcp.setEnabled", json!({"server":"alpha", "enabled":false}))
        .await
        .unwrap();
    let (after_disable, tail) = send(&service, &mock, "without the server").await;
    assert_eq!(
        after_disable, prompt,
        "the session prompt must stay byte-identical"
    );
    assert!(tail.contains("removeMcpServer: alpha"), "{tail}");
    assert!(!tail.contains("addMcpServer: alpha"), "{tail}");

    service
        .call("mcp.setEnabled", json!({"server":"alpha", "enabled":true}))
        .await
        .unwrap();
    let (after_enable, tail) = send(&service, &mock, "with the server again").await;
    assert_eq!(after_enable, prompt);
    assert!(tail.contains("addMcpServer: alpha — Web search"), "{tail}");
    assert!(tail.contains("discover with mcp"), "{tail}");
    assert_no_connections(&service).await;

    let store = Store::new(home.path(), home.path());
    let saved = store.load(None).await.unwrap().unwrap();
    // The prompt directory is the one captured when the session started.
    assert_eq!(
        saved.initial_mcp_catalog,
        vec![PromptServer {
            name: "alpha".into(),
            description: Some("Web search".into()),
        }]
    );
    // Every transition stays recorded so the notices replay deterministically.
    let catalog_changes: Vec<_> = saved
        .context_changes
        .iter()
        .filter(|change| change.mcp_catalog.is_some())
        .collect();
    assert_eq!(catalog_changes.len(), 2);
    assert!(catalog_changes[0].mcp_catalog.as_ref().unwrap().is_empty());
    assert_eq!(
        catalog_changes[1].mcp_catalog.as_ref().unwrap()[0].name,
        "alpha"
    );

    // File changes alone do not silently change an active configuration.
    write_mcp(
        home.path(),
        json!({"beta":{"command":"must-not-start", "description":"Repository search"}}),
    )
    .await;
    let (before_reload, tail) = send(&service, &mock, "before reload").await;
    assert_eq!(before_reload, prompt);
    assert!(!tail.contains("beta"), "{tail}");
    service.call("agent.reload", json!({})).await.unwrap();
    let (after_reload, tail) = send(&service, &mock, "after reload").await;
    assert_eq!(
        after_reload, prompt,
        "reloading configuration must not rewrite the session prompt"
    );
    assert!(
        tail.contains("addMcpServer: beta — Repository search"),
        "{tail}"
    );
    assert!(tail.contains("removeMcpServer: alpha"), "{tail}");
    tokio::fs::write(home.path().join(".config/sparrow/mcp.json"), "{")
        .await
        .unwrap();
    assert!(service.call("agent.reload", json!({})).await.is_err());
    let (after_failure, tail) = send(&service, &mock, "after failed reload").await;
    assert_eq!(after_failure, prompt);
    // A rejected reload appends no further delta.
    assert_eq!(tail.matches("addMcpServer: beta").count(), 1, "{tail}");
    let saved = store.load(None).await.unwrap().unwrap();
    assert_eq!(saved.mcp_catalog_at(saved.messages.len())[0].name, "beta");
    service.close().await.unwrap();

    // Resume keeps the recorded directory and reports configuration drift as a delta.
    write_mcp(
        home.path(),
        json!({
            "gamma":{"command":"must-not-start"},
            "delta":{"command":"must-not-start", "description":"Pre-first-turn server", "disabled":true}
        }),
    )
    .await;
    let resumed = Service::new(home.path().into(), home.path().into()).unwrap();
    resumed
        .call("agent.initialize", json!({"resume":true}))
        .await
        .unwrap();
    let (resumed_prompt, tail) = send(&resumed, &mock, "continue the session").await;
    assert_eq!(
        resumed_prompt, prompt,
        "resuming a session keeps its captured prompt"
    );
    assert!(tail.contains("addMcpServer: gamma"), "{tail}");
    assert!(tail.contains("removeMcpServer: alpha"), "{tail}");
    assert!(!tail.contains("delta"), "{tail}");
    let recovered = store.load(None).await.unwrap().unwrap();
    assert_eq!(recovered.initial_mcp_catalog[0].name, "alpha");
    assert_eq!(
        recovered.mcp_catalog_at(recovered.messages.len())[0].name,
        "gamma"
    );

    // A new session starts its own directory from the live configuration,
    // including any MCP toggles made before its first prompt is sent.
    resumed.call("session.new", json!({})).await.unwrap();
    resumed
        .call("mcp.setEnabled", json!({"server":"delta", "enabled":true}))
        .await
        .unwrap();
    let (fresh_prompt, tail) = send(&resumed, &mock, "start over").await;
    for value in ["gamma", "delta", "Pre-first-turn server"] {
        assert!(
            !fresh_prompt.contains(value),
            "unexpected {value} in system prompt: {fresh_prompt}"
        );
        assert!(tail.contains(value), "missing {value} in tail: {tail}");
    }
    for value in ["alpha", "beta"] {
        assert!(!fresh_prompt.contains(value), "{value}: {fresh_prompt}");
        assert!(!tail.contains(value), "{value}: {tail}");
    }
    // A fresh session starts from the live configuration, so it appends no delta.
    assert!(!tail.contains("[Available MCP tools changed]"), "{tail}");
    let fresh = store.load(None).await.unwrap().unwrap();
    assert_ne!(fresh.id, recovered.id);
    assert_eq!(
        fresh
            .initial_mcp_catalog
            .iter()
            .map(|server| server.name.as_str())
            .collect::<Vec<_>>(),
        vec!["delta", "gamma"]
    );
    assert!(fresh.context_changes.is_empty());
    resumed.close().await.unwrap();
    server.abort();
    let _ = server.await;
}
