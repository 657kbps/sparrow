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

/// A manager pointed at a mock server that lists `tools`.
async fn searchable(
    tools: Vec<Value>,
) -> (tempfile::TempDir, Arc<Manager>, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let app = axum::Router::new().route(
        "/mcp",
        axum::routing::post(move |axum::Json(request): axum::Json<Value>| {
            let tools = tools.clone();
            async move {
                use axum::response::IntoResponse;
                let result = match request["method"].as_str() {
                    Some("initialize") => json!({"protocolVersion":request["params"]["protocolVersion"],"capabilities":{"tools":{}},"serverInfo":{"name":"test","version":"1"}}),
                    Some("tools/list") => json!({"tools": tools}),
                    _ => return axum::http::StatusCode::NO_CONTENT.into_response(),
                };
                axum::Json(json!({"jsonrpc":"2.0","id":request["id"],"result":result})).into_response()
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let home = tempfile::tempdir().unwrap();
    tokio::fs::create_dir_all(home.path().join(".config/sparrow"))
        .await
        .unwrap();
    tokio::fs::write(
        home.path().join(".config/sparrow/mcp.json"),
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
    (home, manager, server)
}

/// Total matches and the reported tool names of one discovery result.
fn reported(output: &ToolOutput) -> (usize, Vec<String>) {
    let report: Value = serde_json::from_str(&output.text).unwrap();
    let names = report["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect();
    (report["matched"].as_u64().unwrap() as usize, names)
}

#[tokio::test]
async fn search_ranks_name_matches_above_description_matches() {
    let (_home, manager, server) = searchable(vec![
        json!({"name":"ticketing_create","description":"Create an issue","inputSchema":{"type":"object"}}),
        json!({"name":"jira_create_issue","description":"Open a ticket","inputSchema":{"type":"object"}}),
    ])
    .await;
    let output = manager
        .execute(json!({"search":"issue"}), &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        reported(&output),
        (
            2,
            vec![
                "server:jira_create_issue".to_owned(),
                "server:ticketing_create".to_owned(),
            ]
        )
    );
    manager.close().await;
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn search_matches_terms_by_token_prefix_not_substring() {
    let (_home, manager, server) = searchable(vec![
        json!({"name":"searchSlackMessages","description":"Find messages","inputSchema":{"type":"object"}}),
    ])
    .await;
    for (query, matched) in [
        // Separators and camelCase split the name; case is irrelevant.
        ("SLACK", 1),
        // A term prefixes a token, so a partial word still matches.
        ("  mess\t", 1),
        // A middle-of-token substring is not a match.
        ("lack", 0),
    ] {
        let output = manager
            .execute(json!({"search":query}), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(reported(&output).0, matched, "search {query:?}");
    }
    manager.close().await;
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn search_returns_the_best_eight_and_reports_the_total_match_count() {
    let tools = (0..10)
        .map(|index| json!({"name":format!("bulk_{index}"),"description":"noise","inputSchema":{"type":"object"}}))
        .collect();
    let (_home, manager, server) = searchable(tools).await;
    let output = manager
        .execute(json!({"search":"bulk"}), &CancellationToken::new())
        .await
        .unwrap();
    let (matched, names) = reported(&output);
    assert_eq!((matched, names.len()), (10, 8));
    // Only the reported tools enter the model-facing catalog.
    assert_eq!(manager.declarations().len(), 8);
    let output = manager
        .execute(
            json!({"search":"bulk","limit":3}),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        reported(&output),
        (
            10,
            vec![
                "server:bulk_0".to_owned(),
                "server:bulk_1".to_owned(),
                "server:bulk_2".to_owned(),
            ]
        )
    );
    // Listing a server keeps the full catalog page instead of the search window.
    let output = manager
        .execute(json!({"server":"server"}), &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(reported(&output).0, 10);
    assert_eq!(reported(&output).1.len(), 10);
    manager.close().await;
    server.abort();
    let _ = server.await;
}

/// Tool names of the model-visible catalog, in declaration order.
fn exposed_tools(manager: &Manager) -> Vec<String> {
    manager
        .declarations()
        .into_iter()
        .map(|declaration| match declaration.target {
            Target::Mcp { tool, .. } => tool,
            _ => unreachable!("MCP declarations always target an MCP tool"),
        })
        .collect()
}

#[tokio::test]
async fn search_indexes_argument_names_and_descriptions() {
    let (_home, manager, server) = searchable(vec![
        json!({"name":"issue_create","description":"Create a record","inputSchema":{"type":"object","properties":{"ticket_priority":{"type":"string","description":"How urgent this is"}}}}),
        json!({"name":"note_write","description":"Write a note","inputSchema":{"type":"object","properties":{"text":{"type":"string"}}}}),
    ])
    .await;
    for (query, matched) in [
        // The term only appears as an argument name.
        ("priority", 1),
        // The term only appears in an argument description.
        ("urgent", 1),
        ("archive", 0),
    ] {
        let output = manager
            .execute(json!({"search":query}), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(reported(&output).0, matched, "search {query:?}");
    }
    manager.close().await;
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn exposed_catalog_keeps_the_most_recent_searches_within_its_bound() {
    let tools = ["alpha", "beta", "gamma", "delta", "epsilon"]
        .into_iter()
        .flat_map(|group| {
            (0..8).map(move |index| {
                json!({"name":format!("{group}_{index}"),"description":"noise","inputSchema":{"type":"object"}})
            })
        })
        .collect();
    let (_home, manager, server) = searchable(tools).await;
    for group in ["alpha", "beta", "gamma", "delta", "epsilon"] {
        manager
            .execute(json!({"search":group}), &CancellationToken::new())
            .await
            .unwrap();
    }
    let exposed = exposed_tools(&manager);
    assert_eq!(exposed.len(), 32);
    assert!(!exposed.iter().any(|tool| tool.starts_with("alpha_")));
    assert!(exposed.iter().any(|tool| tool.starts_with("epsilon_")));
    manager.close().await;
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn calling_an_exposed_tool_keeps_it_past_older_selections() {
    let tools = ["alpha", "beta", "gamma", "delta", "epsilon"]
        .into_iter()
        .flat_map(|group| {
            (0..8).map(move |index| {
                json!({"name":format!("{group}_{index}"),"description":"noise","inputSchema":{"type":"object"}})
            })
        })
        .collect();
    let (_home, manager, server) = searchable(tools).await;
    for group in ["alpha", "beta", "gamma", "delta"] {
        manager
            .execute(json!({"search":group}), &CancellationToken::new())
            .await
            .unwrap();
    }
    let declaration = manager
        .declarations()
        .into_iter()
        .find(|declaration| matches!(&declaration.target, Target::Mcp { tool, .. } if tool == "alpha_0"))
        .expect("the search exposes alpha_0");
    manager.resolve_call(&declaration.name, &json!({})).unwrap();
    manager
        .execute(json!({"search":"epsilon"}), &CancellationToken::new())
        .await
        .unwrap();
    let exposed = exposed_tools(&manager);
    assert_eq!(exposed.len(), 32);
    // The called tool survives; the oldest selections of its group do not.
    assert!(exposed.contains(&"alpha_0".to_owned()));
    assert!(!exposed.contains(&"alpha_1".to_owned()));
    manager.close().await;
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn wide_search_and_listing_paginate_without_breaking_the_32_tool_catalog_bound() {
    let tools = (0..40)
        .map(|index| {
            json!({"name":format!("bulk_{index}"),"description":"noise","inputSchema":{"type":"object"}})
        })
        .collect();
    let (_home, manager, server) = searchable(tools).await;
    // Listing browses pages without adding tools to the model-visible catalog.
    let list_page_1 = manager
        .execute(
            json!({"server":"server","limit":25}),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let report: Value = serde_json::from_str(&list_page_1.text).unwrap();
    assert_eq!(report["matched"], 40);
    assert_eq!(report["returned"], 25);
    assert_eq!(report["nextOffset"], 25);
    assert!(report["tools"][0].get("modelName").is_none());
    assert!(manager.declarations().is_empty());

    let list_page_2 = manager
        .execute(
            json!({"server":"server","offset":25,"limit":25}),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let report: Value = serde_json::from_str(&list_page_2.text).unwrap();
    assert_eq!(report["matched"], 40);
    assert_eq!(report["returned"], 15);
    assert!(report.get("nextOffset").is_none());
    assert_eq!(report["tools"][14]["name"], "server:bulk_39");

    // Search returns up to 100 results per page while keeping only the top 32 callable.
    let output = manager
        .execute(
            json!({"search":"bulk","limit":50}),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let report: Value = serde_json::from_str(&output.text).unwrap();
    assert_eq!(report["matched"], 40);
    assert_eq!(report["returned"], 40);
    assert!(report.get("nextOffset").is_none());
    assert!(report["tools"][0].get("modelName").is_some());
    assert!(report["tools"][31].get("modelName").is_some());
    assert!(report["tools"][32].get("modelName").is_none());
    let mut exposed = exposed_tools(&manager);
    exposed.sort();
    let mut expected_tools: Vec<String> = (0..32).map(|index| format!("bulk_{index}")).collect();
    expected_tools.sort();
    assert_eq!(exposed, expected_tools);
    manager.close().await;
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn search_retires_lower_ranked_matches_first() {
    let mut tools: Vec<Value> = (0..31)
        .map(|index| {
            json!({"name":format!("bulk_{index}"),"description":"noise","inputSchema":{"type":"object"}})
        })
        .collect();
    tools.push(json!({"name":"issue_create","description":"Create a record","inputSchema":{"type":"object"}}));
    tools.push(json!({"name":"ticketing_create","description":"Create an issue","inputSchema":{"type":"object"}}));
    let (_home, manager, server) = searchable(tools).await;
    manager
        .execute(json!({"search":"issue"}), &CancellationToken::new())
        .await
        .unwrap();
    manager
        .execute(
            json!({"search":"bulk","limit":31}),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let exposed = exposed_tools(&manager);
    assert_eq!(exposed.len(), 32);
    // The name match outranks the description-only match, so the latter is retired first.
    assert!(exposed.contains(&"issue_create".to_owned()));
    assert!(!exposed.contains(&"ticketing_create".to_owned()));
    manager.close().await;
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn disabling_a_server_releases_its_exposed_catalog_slots() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let app = axum::Router::new().route(
        "/mcp",
        axum::routing::post(|axum::Json(request): axum::Json<Value>| async move {
            use axum::response::IntoResponse;
            let tools: Vec<Value> = (0..20)
                .map(|index| json!({"name":format!("tool_{index}"),"inputSchema":{"type":"object"}}))
                .collect();
            let result = match request["method"].as_str() {
                Some("initialize") => json!({"protocolVersion":request["params"]["protocolVersion"],"capabilities":{"tools":{}},"serverInfo":{"name":"test","version":"1"}}),
                Some("tools/list") => json!({"tools": tools}),
                _ => return axum::http::StatusCode::NO_CONTENT.into_response(),
            };
            axum::Json(json!({"jsonrpc":"2.0","id":request["id"],"result":result})).into_response()
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let home = tempfile::tempdir().unwrap();
    tokio::fs::create_dir_all(home.path().join(".config/sparrow"))
        .await
        .unwrap();
    tokio::fs::write(
        home.path().join(".config/sparrow/mcp.json"),
        serde_json::to_vec(&json!({
            "mcpServers":{
                "alpha":{"url":url},
                "beta":{"url":url}
            },
            "settings":{"timeoutMs":2000}
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    let manager = Manager::load(home.path(), home.path(), watch::channel(0).0)
        .await
        .unwrap();
    manager
        .execute(
            json!({"server":"alpha","search":"tool","limit":20}),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    manager
        .execute(
            json!({"server":"beta","search":"tool","limit":20}),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(manager.declarations().len(), 32);
    // Disabling beta must free its 20 slots so alpha can reclaim the full 32-tool budget.
    manager.set_enabled("beta", false).await.unwrap();
    assert_eq!(manager.declarations().len(), 12);
    manager
        .execute(
            json!({"server":"alpha","search":"tool","limit":20}),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(manager.declarations().len(), 20);
    manager.close().await;
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn search_splits_acronyms_follows_local_refs_and_prefers_term_coverage_and_exact_matches() {
    let (_home, manager, server) = searchable(vec![
        json!({"name":"getHTTPResponse","description":"Fetch payload","inputSchema":{"type":"object"}}),
        json!({"name":"readme_open","description":"Open documentation","inputSchema":{"type":"object"}}),
        json!({"name":"read_file","description":"Read file contents","inputSchema":{"type":"object"}}),
        json!({
            "name":"record_upsert",
            "description":"Save record",
            "inputSchema":{
                "type":"object",
                "properties":{"filter":{"$ref":"#/$defs/Filter"}},
                "$defs":{"Filter":{"type":"object","properties":{"workspace_slug":{"type":"string","description":"Target workspace"}}}}
            }
        }),
        json!({"name":"slack_list_channels","description":"List channels","inputSchema":{"type":"object"}}),
        json!({"name":"slack_delete_message","description":"Remove a post","inputSchema":{"type":"object"}}),
        json!({"name":"email_send","description":"Send message with slack link","inputSchema":{"type":"object"}}),
    ])
    .await;
    // Acronym boundary in camelCase.
    let output = manager
        .execute(json!({"search":"response"}), &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        reported(&output),
        (1, vec!["server:getHTTPResponse".to_owned()])
    );
    // Local $ref -> $defs argument indexing.
    let output = manager
        .execute(json!({"search":"slug"}), &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        reported(&output),
        (1, vec!["server:record_upsert".to_owned()])
    );
    // Exact token match outranks prefix match in the same field.
    let output = manager
        .execute(json!({"search":"read"}), &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        reported(&output).1,
        vec![
            "server:read_file".to_owned(),
            "server:readme_open".to_owned()
        ]
    );
    // Multi-term query ranks full-coverage tool above partial matches.
    let output = manager
        .execute(
            json!({"search":"slack delete message"}),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(reported(&output).1[0], "server:slack_delete_message");
    manager.close().await;
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn global_search_tolerate_unavailable_servers_and_invalid_tool_schemas() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let app = axum::Router::new().route(
        "/mcp",
        axum::routing::post(|axum::Json(request): axum::Json<Value>| async move {
            use axum::response::IntoResponse;
            let result = match request["method"].as_str() {
                Some("initialize") => json!({"protocolVersion":request["params"]["protocolVersion"],"capabilities":{"tools":{}},"serverInfo":{"name":"test","version":"1"}}),
                Some("tools/list") => json!({"tools":[
                    {"name":"broken_echo","inputSchema":{"$ref":"file:///etc/passwd"}},
                    {"name":"good_echo","inputSchema":{"type":"object"}}
                ]}),
                _ => return axum::http::StatusCode::NO_CONTENT.into_response(),
            };
            axum::Json(json!({"jsonrpc":"2.0","id":request["id"],"result":result})).into_response()
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let home = tempfile::tempdir().unwrap();
    tokio::fs::create_dir_all(home.path().join(".config/sparrow"))
        .await
        .unwrap();
    tokio::fs::write(
        home.path().join(".config/sparrow/mcp.json"),
        serde_json::to_vec(&json!({
            "mcpServers":{
                "healthy":{"url":url},
                "broken":{"command":"definitely-missing-mcp-binary"}
            },
            "settings":{"timeoutMs":2000}
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    let manager = Manager::load(home.path(), home.path(), watch::channel(0).0)
        .await
        .unwrap();
    let output = manager
        .execute(json!({"search":"echo"}), &CancellationToken::new())
        .await
        .unwrap();
    let report: Value = serde_json::from_str(&output.text).unwrap();
    assert_eq!(report["matched"], 2);
    assert_eq!(report["unavailable"][0]["server"], "broken");
    // Only the valid tool is exposed; the malformed one stays out of declarations.
    assert_eq!(exposed_tools(&manager), vec!["good_echo"]);
    assert!(
        report["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "healthy:broken_echo" && tool["invalidSchema"] == true)
    );
    manager.close().await;
    server.abort();
    let _ = server.await;
}

#[test]
fn blank_search_is_rejected() {
    assert!(validate_args(&json!({"search":"  "})).is_err());
    assert!(validate_args(&json!({"search":"---"})).is_err());
    assert!(validate_args(&json!({"search":"bulk issue"})).is_ok());
}
