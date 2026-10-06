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

async fn assert_prompt(service: &Service, mock: &MockState, required: &[&str], absent: &[&str]) {
    prompt_and_wait(service, "use available tools").await;
    let requests = mock.requests.lock().await;
    let text = requests.last().unwrap()["messages"][0]["content"]
        .as_str()
        .unwrap();
    assert!(text.contains("You are a coding assistant"));
    for value in required {
        assert!(text.contains(value), "missing {value}: {text}");
    }
    for value in absent {
        assert!(!text.contains(value), "unexpected {value}: {text}");
    }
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
async fn mcp_prompt_catalog_initializes_toggles_reloads_and_recovers_without_connecting() {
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
    assert_prompt(
        &service,
        &mock,
        &["alpha", "Web search", "Keep project instructions"],
        &[
            "hidden",
            "private-env",
            "private-endpoint",
            "must-not-start",
        ],
    )
    .await;
    service
        .call("mcp.setEnabled", json!({"server":"alpha", "enabled":false}))
        .await
        .unwrap();
    assert_prompt(
        &service,
        &mock,
        &["Keep project instructions"],
        &["alpha", "Available MCP servers"],
    )
    .await;
    service
        .call("mcp.setEnabled", json!({"server":"alpha", "enabled":true}))
        .await
        .unwrap();
    assert_prompt(&service, &mock, &["alpha", "Web search"], &["hidden"]).await;
    let store = Store::new(home.path(), home.path());
    let saved = store.load(None).await.unwrap().unwrap();
    let changes = saved.context_changes.len();
    assert_eq!(changes, 2);
    assert_eq!(
        saved.initial_mcp_catalog,
        vec![PromptServer {
            name: "alpha".into(),
            description: Some("Web search".into()),
        }]
    );
    assert_eq!(saved.mcp_catalog_at(0)[0].name, "alpha");
    assert!(saved.mcp_catalog_at(saved.context_changes[0].at).is_empty());
    assert_eq!(
        saved.mcp_catalog_at(saved.context_changes[1].at)[0].name,
        "alpha"
    );
    assert_prompt(&service, &mock, &["alpha", "Web search"], &[]).await;
    assert_eq!(
        store
            .load(None)
            .await
            .unwrap()
            .unwrap()
            .context_changes
            .len(),
        changes
    );

    // File changes alone do not silently change an active configuration.
    write_mcp(
        home.path(),
        json!({"beta":{"command":"must-not-start", "description":"Repository search"}}),
    )
    .await;
    assert_prompt(&service, &mock, &["alpha", "Web search"], &["beta"]).await;
    service.call("agent.reload", json!({})).await.unwrap();
    assert_prompt(
        &service,
        &mock,
        &["beta", "Repository search", "Keep project instructions"],
        &["alpha", "Web search"],
    )
    .await;
    tokio::fs::write(home.path().join(".config/sparrow/mcp.json"), "{")
        .await
        .unwrap();
    assert!(service.call("agent.reload", json!({})).await.is_err());
    assert_prompt(&service, &mock, &["beta", "Repository search"], &["alpha"]).await;
    let saved = store.load(None).await.unwrap().unwrap();
    assert_eq!(saved.mcp_catalog_at(saved.messages.len())[0].name, "beta");
    service.close().await.unwrap();

    // Resume refreshes configuration without rewriting the historical directory.
    write_mcp(home.path(), json!({"gamma":{"command":"must-not-start"}})).await;
    let resumed = Service::new(home.path().into(), home.path().into()).unwrap();
    resumed
        .call("agent.initialize", json!({"resume":true}))
        .await
        .unwrap();
    assert_prompt(
        &resumed,
        &mock,
        &["gamma", "Keep project instructions"],
        &["alpha", "beta", "Repository search"],
    )
    .await;
    let recovered = store.load(None).await.unwrap().unwrap();
    assert_eq!(recovered.mcp_catalog_at(0)[0].name, "alpha");
    assert_eq!(
        recovered.mcp_catalog_at(recovered.messages.len())[0].name,
        "gamma"
    );
    resumed.call("session.new", json!({})).await.unwrap();
    assert_prompt(
        &resumed,
        &mock,
        &["gamma", "Keep project instructions"],
        &["alpha", "beta"],
    )
    .await;
    let fresh = store.load(None).await.unwrap().unwrap();
    assert_ne!(fresh.id, recovered.id);
    assert_eq!(fresh.initial_mcp_catalog[0].name, "gamma");
    resumed.close().await.unwrap();
    server.abort();
    let _ = server.await;
}
