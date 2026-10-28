use super::*;

#[tokio::test]
async fn prompt_catalog_is_sorted_bounded_private_and_lazy() {
    let home = tempfile::tempdir().unwrap();
    tokio::fs::create_dir_all(home.path().join(".config/sparrow"))
        .await
        .unwrap();
    let manager = Manager::load(home.path(), home.path(), watch::channel(0).0)
        .await
        .unwrap();
    assert!(manager.prompt_catalog().is_empty());
    manager.close().await;
    let config = json!({"mcpServers": {
        "zulu": {"url":"http://localhost:1/private-endpoint", "headers":{"Authorization":"private-token"}},
        "alpha": {"command":"must-not-start", "args":["private-argument"], "env":{"SECRET":"private-env"},
            "description":"  Web\n search\tand URL\u{001b} reading  "},
        "long": {"command":"must-not-start", "description":"界".repeat(300)},
        "blank": {"command":"must-not-start", "description":" \n\t "},
        "disabled": {"command":"must-not-start", "disabled":true, "description":"hidden description"}
    }});
    tokio::fs::write(
        home.path().join(".config/sparrow/mcp.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .await
    .unwrap();
    let manager = Manager::load(home.path(), home.path(), watch::channel(0).0)
        .await
        .unwrap();
    let catalog = manager.prompt_catalog();
    assert_eq!(
        catalog
            .iter()
            .map(|server| server.name.as_str())
            .collect::<Vec<_>>(),
        ["alpha", "blank", "long", "zulu"]
    );
    assert_eq!(
        catalog[0].description.as_deref(),
        Some("Web search and URL reading")
    );
    assert!(catalog[1].description.is_none());
    assert_eq!(
        catalog[2].description.as_ref().unwrap().chars().count(),
        200
    );
    assert!(catalog[3].description.is_none());
    let encoded = serde_json::to_string(&catalog).unwrap();
    for secret in [
        "private-endpoint",
        "private-token",
        "private-argument",
        "private-env",
        "must-not-start",
        "hidden description",
    ] {
        assert!(!encoded.contains(secret));
    }
    assert!(manager.declarations().is_empty());
    assert!(manager.snapshots().iter().all(|server| !server.tools_known
        && matches!(server.status, McpStatus::NotConnected | McpStatus::Disabled)));
    manager.set_enabled("alpha", false).await.unwrap();
    assert!(
        !manager
            .prompt_catalog()
            .iter()
            .any(|server| server.name == "alpha")
    );
    manager.set_enabled("alpha", true).await.unwrap();
    assert_eq!(manager.prompt_catalog(), catalog);
    assert_eq!(manager.snapshots()[0].status, McpStatus::NotConnected);
    // A transient transport status never rewrites the prompt directory.
    manager.status(&manager.entries["alpha"], McpStatus::Failed);
    assert_eq!(manager.prompt_catalog(), catalog);
    manager.status(&manager.entries["alpha"], McpStatus::Connected);
    assert_eq!(manager.prompt_catalog(), catalog);
    manager.status(&manager.entries["alpha"], McpStatus::NotConnected);
    assert_eq!(manager.prompt_catalog(), catalog);
    manager.close().await;
}

#[tokio::test]
async fn prompt_descriptions_do_not_change_saved_declaration_identity() {
    let home = tempfile::tempdir().unwrap();
    tokio::fs::create_dir_all(home.path().join(".config/sparrow"))
        .await
        .unwrap();
    let path = home.path().join(".config/sparrow/mcp.json");
    tokio::fs::write(
        &path,
        br#"{"mcpServers":{"server":{"command":"must-not-start"}}}"#,
    )
    .await
    .unwrap();
    let manager = Manager::load(home.path(), home.path(), watch::channel(0).0)
        .await
        .unwrap();
    let tool: Tool =
        serde_json::from_value(json!({"name":"echo", "inputSchema":{"type":"object"}})).unwrap();
    let declaration = Manager::declaration("server", &manager.entries["server"], &tool);
    // Match the pre-description serialization, preserving legacy fingerprints.
    let definition = json!({"command":"must-not-start", "args":[], "env":{}, "inheritEnv":true,
        "cwd":null, "url":null, "type":null, "headers":{}, "disabled":false});
    let expected = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&definition).unwrap())
    );
    assert_eq!(Manager::source(&manager.entries["server"]), expected);
    tokio::fs::write(
        &path,
        br#"{"mcpServers":{"server":{"command":"must-not-start","description":"New purpose"}}}"#,
    )
    .await
    .unwrap();
    let restored = Manager::load(home.path(), home.path(), watch::channel(0).0)
        .await
        .unwrap();
    restored
        .restore_declarations(std::slice::from_ref(&declaration))
        .unwrap();
    assert_eq!(restored.declarations(), vec![declaration]);
    assert_eq!(
        restored.prompt_catalog()[0].description.as_deref(),
        Some("New purpose")
    );
    manager.close().await;
    restored.close().await;
}
