use super::*;

#[cfg(unix)]
#[tokio::test]
async fn reload_closes_old_mcp_children_but_failed_reload_keeps_the_existing_connection() {
    use crate::protocol::McpStatus;
    let (home, service, _, server) = fixture("plain", json!({"*":"allow"})).await;
    let script = r#"
printf '%s' "$$" > reload-child.pid
while IFS= read -r request; do
    id_pattern='"id":([0-9]+|"[^"]+")'
    [[ $request =~ $id_pattern ]] || continue
    id=${BASH_REMATCH[1]}
    if [[ $request == *'"method":"initialize"'* ]]; then
        version_pattern='"protocolVersion":"([^"]+)"'
        [[ $request =~ $version_pattern ]] || exit 1
        result='{"protocolVersion":"'${BASH_REMATCH[1]}'","capabilities":{"tools":{}},"serverInfo":{"name":"reload-fixture","version":"1"}}'
    elif [[ $request == *'"method":"tools/list"'* ]]; then
        result='{"tools":[{"name":"old-tool","inputSchema":{"type":"object"}}]}'
    else
        continue
    fi
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#;
    write(
        home.path(),
        "mcp.json",
        &json!({"mcpServers":{"old":{"command":"bash","args":["-c",script]}}}),
    )
    .await;
    reload(&service).await;
    service
        .call("mcp.discover", json!({"server":"old"}))
        .await
        .unwrap();
    let mut changes = service.subscribe();
    tokio::time::timeout(Duration::from_secs(3), async {
        while state(&service).await.mcp_servers[0].status != McpStatus::Connected {
            changes.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert_eq!(state(&service).await.mcp_servers[0].tools, ["old-tool"]);
    let pid: i32 = tokio::fs::read_to_string(home.path().join("reload-child.pid"))
        .await
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(unsafe { libc::kill(pid, 0) }, 0);
    let models = read(home.path(), "models.json").await;
    write(home.path(), "models.json", &json!({"providers":[]})).await;
    write(
        home.path(),
        "mcp.json",
        &json!({"mcpServers":{"new":{"command":"must-not-start","disabled":true}}}),
    )
    .await;
    assert!(service.call("agent.reload", json!({})).await.is_err());
    assert_eq!(
        state(&service).await.mcp_servers[0].status,
        McpStatus::Connected
    );
    assert_eq!(unsafe { libc::kill(pid, 0) }, 0);
    write(home.path(), "models.json", &models).await;
    reload(&service).await;
    let snapshot = state(&service).await;
    assert_eq!(snapshot.mcp_servers.len(), 1);
    assert_eq!(snapshot.mcp_servers[0].name, "new");
    assert_eq!(snapshot.mcp_servers[0].status, McpStatus::Disabled);
    assert!(!snapshot.mcp_servers[0].tools_known);
    assert!(snapshot.mcp_servers[0].tools.is_empty());
    tokio::time::timeout(Duration::from_secs(2), async {
        while unsafe { libc::kill(pid, 0) } == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("old MCP child survived reload");
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn reload_applies_project_mcp_overrides() {
    use crate::protocol::McpStatus;
    let (home, service, _, server) = fixture("plain", json!({"*":"allow"})).await;
    write(
        home.path(),
        "mcp.json",
        &json!({"mcpServers":{"local":{"command":"definitely-missing","disabled":true}}}),
    )
    .await;
    reload(&service).await;
    assert_eq!(
        state(&service).await.mcp_servers[0].status,
        McpStatus::Disabled
    );
    // The project re-enables the globally disabled server.
    tokio::fs::create_dir_all(home.path().join(".sparrow"))
        .await
        .unwrap();
    tokio::fs::write(
        home.path().join(".sparrow/mcp.json"),
        serde_json::to_vec(&json!({"mcpServers":{"local":{"disabled":false}}})).unwrap(),
    )
    .await
    .unwrap();
    reload(&service).await;
    let snapshot = state(&service).await;
    assert_eq!(snapshot.mcp_servers[0].name, "local");
    assert!(snapshot.mcp_servers[0].enabled);
    assert_eq!(snapshot.mcp_servers[0].status, McpStatus::NotConnected);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}
