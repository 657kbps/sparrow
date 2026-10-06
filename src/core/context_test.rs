use super::*;
use crate::core::{
    config::{Config, Models},
    registry::{self, Grammar},
    session::{Message, Store, ToolCall, repair_calls},
};

fn fixture() -> Session {
    let models: Models =
        serde_json::from_str(include_str!("../../assets/models.example.json")).unwrap();
    Session::new(
        std::path::Path::new("/tmp"),
        &models.default_selection(&Config::default()).unwrap(),
        "old".into(),
    )
}
fn mcp_declaration() -> Declaration {
    Declaration {
        name: "mcp_searxng_searxng_web_search_67de6cbbfe3a3357e12f".into(),
        description: "Search the web".into(),
        parameters: serde_json::json!({"type":"object","properties":{"query":{"type":"string"}}}),
        grammar: None,
        target: registry::Target::Mcp {
            server: "searxng".into(),
            tool: "searxng_web_search".into(),
            source: "fingerprint".into(),
        },
    }
}
#[test]
fn mcp_titles_use_saved_targets_without_changing_calls_or_results() {
    use crate::protocol::ItemKind;
    let mut session = fixture();
    let declaration = mcp_declaration();
    let mut declarations = tools::definitions();
    declarations.push(declaration.clone());
    session.sync_tools(declarations);
    session.messages.push(Message::user("search".into()));
    session.messages.push(Message {
        calls: vec![
            ToolCall {
                id: "direct".into(),
                name: declaration.name.clone(),
                arguments: r#"{"query":"rust"}"#.into(),
            },
            ToolCall {
                id: "gateway".into(),
                name: "mcp".into(),
                arguments: r#"{"tool":"searxng:searxng_web_search","args":{"query":"rust"}}"#
                    .into(),
            },
            ToolCall {
                id: "unknown".into(),
                name: "mcp_unknown_hash".into(),
                arguments: r#"{"query":"rust"}"#.into(),
            },
        ],
        ..Message::assistant()
    });
    for call in session.messages[1].calls.clone() {
        session.messages.push(Message {
            role: "tool".into(),
            tool_call_id: call.id,
            tool_name: call.name,
            text: "search results".into(),
            started_at: 10,
            finished_at: Some(20),
            ..Message::default()
        });
    }
    let original = serde_json::to_value(&session).unwrap();
    let items = session.items();
    assert_eq!(serde_json::to_value(&session).unwrap(), original);
    let projected: Vec<_> = items
        .iter()
        .filter(|item| item.kind == ItemKind::ToolCall)
        .collect();
    assert_eq!(projected[0].tool_name.as_deref(), Some("mcp"));
    assert_eq!(
        projected[0].command.as_deref(),
        Some("searxng:searxng_web_search")
    );
    assert_eq!(projected[0].text, "searxng:searxng_web_search");
    assert_eq!(projected[0].status.as_deref(), Some("success"));
    assert_eq!(projected[0].output.as_deref(), Some("search results"));
    assert_eq!(projected[0].started_at, Some(10));
    assert_eq!(projected[0].finished_at, Some(20));
    assert_eq!(projected[1].tool_name.as_deref(), Some("mcp"));
    assert_eq!(
        projected[1].command.as_deref(),
        Some("tool::searxng:searxng_web_search")
    );
    assert_eq!(projected[2].tool_name.as_deref(), Some("mcp_unknown_hash"));
    assert_eq!(projected[2].command.as_deref(), Some(r#"{"query":"rust"}"#));
    session.sync_tools(tools::definitions());
    session.first_kept = session.messages.len();
    let restored: Session =
        serde_json::from_value(serde_json::to_value(&session).unwrap()).unwrap();
    assert_eq!(restored.items(), items);
    assert_eq!(restored.messages[1].calls[0].name, declaration.name);
    assert_eq!(
        restored.messages[1].calls[0].arguments,
        r#"{"query":"rust"}"#
    );
}
#[test]
fn saved_tool_metadata_respects_additions_removals_and_replacements_at_each_position() {
    let mut session = fixture();
    let mut declaration = mcp_declaration();
    let name = declaration.name.clone();
    assert!(session.tool_declaration_at(&name, 0).is_none());
    session
        .messages
        .push(Message::user("before discovery".into()));
    let mut declarations = tools::definitions();
    declarations.push(declaration.clone());
    session.sync_tools(declarations.clone());
    assert!(session.tool_declaration_at(&name, 0).is_none());
    assert_eq!(session.tool_declaration_at(&name, 1), Some(&declaration));
    session
        .messages
        .push(Message::user("after discovery".into()));
    declaration.description = "Updated search tool".into();
    *declarations.last_mut().unwrap() = declaration.clone();
    session.sync_tools(declarations);
    assert_eq!(
        session.tool_declaration_at(&name, 1).unwrap().description,
        "Search the web"
    );
    assert_eq!(session.tool_declaration_at(&name, 2), Some(&declaration));
    session
        .messages
        .push(Message::user("after replacement".into()));
    session.sync_tools(tools::definitions());
    assert_eq!(session.tool_declaration_at(&name, 2), Some(&declaration));
    assert!(session.tool_declaration_at(&name, 3).is_none());
}
#[test]
fn legacy_sessions_use_current_instructions_without_inventing_history() {
    let mut session = fixture();
    session.messages.push(Message::user("first".into()));
    let mut document = serde_json::to_value(&session).unwrap();
    for key in [
        "initial_instructions",
        "initial_mcp_catalog",
        "initial_tools",
        "context_changes",
    ] {
        document.as_object_mut().unwrap().shift_remove(key);
    }
    let mut session: Session = serde_json::from_value(document).unwrap();
    assert_eq!(session.instructions_at(0), "old");
    assert_eq!(session.current_tools(), tools::definitions());
    session.sync_instructions("new".into());
    assert_eq!(session.instructions_at(0), "old");
    assert_eq!(session.instructions_at(1), "new");
    assert_eq!(session.context_changes.len(), 1);
    assert!(!session.sync_instructions("new".into()));
    assert!(session.mcp_catalog_at(0).is_empty());
    let catalog = vec![super::super::mcp::PromptServer {
        name: "configured".into(),
        description: None,
    }];
    assert!(session.sync_mcp_catalog(catalog.clone()));
    assert!(session.mcp_catalog_at(0).is_empty());
    assert_eq!(session.mcp_catalog_at(1), catalog);
    assert!(!session.sync_mcp_catalog(catalog));
}
#[tokio::test]
async fn recovery_preserves_context_change_positions_and_grammar_metadata() {
    let home = tempfile::tempdir().unwrap();
    let models: Models =
        serde_json::from_str(include_str!("../../assets/models.example.json")).unwrap();
    let mut session = Session::new(
        home.path(),
        &models.default_selection(&Config::default()).unwrap(),
        "old".into(),
    );
    session.messages.push(Message::user("first".into()));
    session.messages.push(Message {
        role: "assistant".into(),
        finished_at: Some(1),
        calls: vec![ToolCall {
            id: "call_1".into(),
            name: "read".into(),
            arguments: "{\"path\":\"x\"}".into(),
        }],
        ..Message::default()
    });
    session.sync_instructions("new".into());
    let mut config = Config::default();
    config.tool_grammars.insert(
        "read".into(),
        Grammar {
            syntax: "regex".into(),
            definition: "[\\s\\S]+".into(),
            input_property: "path".into(),
        },
    );
    session.sync_tools(registry::configured(tools::definitions(), &config).unwrap());
    let catalog = vec![super::super::mcp::PromptServer {
        name: "configured".into(),
        description: Some("Useful metadata".into()),
    }];
    session.sync_mcp_catalog(catalog.clone());
    session.messages.push(Message::user("second".into()));
    session.first_kept = 2;
    repair_calls(&mut session, 1);
    assert_eq!(session.first_kept, 3);
    assert!(session.context_changes.iter().all(|change| change.at == 3));
    assert_eq!(session.instructions_at(2), "old");
    assert_eq!(session.instructions_at(3), "new");
    assert!(session.tools_at(2)[0].grammar.is_none());
    assert!(session.tools_at(3)[0].grammar.is_some());
    let store = Store::new(home.path(), home.path());
    store.save(&session).await.unwrap();
    let restored = store.load(Some(&session.id)).await.unwrap().unwrap();
    assert_eq!(restored.messages.len(), 4);
    assert_eq!(restored.current_tools(), session.current_tools());
    assert_eq!(restored.instructions_at(3), "new");
    assert!(restored.mcp_catalog_at(2).is_empty());
    assert_eq!(restored.mcp_catalog_at(3), catalog);
    assert_eq!(
        restored.context_changes.len(),
        session.context_changes.len()
    );
    let mut invalid = restored;
    invalid.context_changes[0].at = 100;
    store.save(&invalid).await.unwrap();
    assert!(store.load(Some(&invalid.id)).await.is_err());
}
