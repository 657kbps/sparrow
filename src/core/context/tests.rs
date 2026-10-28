use super::*;
use crate::core::{
    config::{Config, Models},
    registry,
    session::{Message, Store, ToolCall, repair_calls},
};

fn fixture() -> Session {
    let models: Models =
        serde_json::from_str(include_str!("../../../tests/fixtures/models.json")).unwrap();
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
        target: registry::Target::Mcp {
            server: "searxng".into(),
            tool: "searxng_web_search".into(),
            source: "fingerprint".into(),
        },
    }
}
#[test]
fn tool_catalog_sync_is_order_independent_but_preserves_real_changes() {
    let mut session = fixture();
    let mut declarations = tools::definitions();
    declarations.extend(crate::core::web::definitions());
    declarations.push(mcp_declaration());
    assert!(session.sync_tools(declarations.clone()));
    assert!(!session.sync_tools(declarations.clone()));
    declarations.reverse();
    assert!(!session.sync_tools(declarations.clone()));
    session.messages.push(Message::user("search".into()));
    assert!(!session.sync_tools(declarations.clone()));
    assert!(session.context_changes.is_empty());

    let search = declarations
        .iter_mut()
        .find(|tool| tool.name == "web_search")
        .unwrap();
    search.description.push_str(" Updated description.");
    assert!(session.sync_tools(declarations.clone()));
    assert_eq!(session.context_changes.len(), 1);
    assert_eq!(session.context_changes[0].added.len(), 1);
    assert_eq!(session.context_changes[0].removed, ["web_search"]);
    assert!(!session.sync_tools(declarations.clone()));
    declarations.retain(|tool| tool.name != "web_fetch");
    assert!(session.sync_tools(declarations.clone()));
    assert!(!session.sync_tools(declarations));
    assert_eq!(session.context_changes.len(), 2);
    assert!(
        session
            .tools_at(0)
            .iter()
            .any(|tool| tool.name == "web_fetch")
    );
    assert!(
        !session
            .current_tools()
            .iter()
            .any(|tool| tool.name == "web_fetch")
    );
}

#[test]
fn file_tool_titles_use_recorded_ranges_but_write_shows_only_the_path() {
    use serde_json::json;
    for (name, args, ranges, expected) in [
        (
            "read",
            json!({"path":"src/core/session.rs", "offset":10, "limit":11}),
            vec![(10, 20)],
            "src/core/session.rs:L10-20",
        ),
        (
            "edit",
            json!({"path":"src/core/session.rs", "edits":[]}),
            vec![(10, 20), (30, 30)],
            "src/core/session.rs:L10-20,L30-30",
        ),
        (
            "write",
            json!({"path":"docs/test.md", "content":"Some words...\nMore words"}),
            vec![],
            "docs/test.md",
        ),
        (
            "read",
            json!({"path":".agents/skills/pdf/SKILL.md"}),
            vec![(1, 10)],
            ".agents/skills/pdf/SKILL.md",
        ),
        ("read", json!({"path":"empty"}), vec![], "empty"),
    ] {
        let mut session = fixture();
        session.messages.push(Message {
            calls: vec![ToolCall {
                id: "call".into(),
                name: name.into(),
                arguments: args.to_string(),
            }],
            ..Message::assistant()
        });
        session.messages.push(Message {
            role: "tool".into(),
            tool_call_id: "call".into(),
            tool_name: name.into(),
            tool_line_ranges: ranges,
            text: "result".into(),
            finished_at: Some(20),
            ..Message::default()
        });
        let original = serde_json::to_value(&session).unwrap();
        let items = session.items();
        assert_eq!(items[0].command.as_deref(), Some(expected));
        assert_eq!(items[0].output.as_deref(), Some("result"));
        assert_eq!(serde_json::to_value(&session).unwrap(), original);
        session.messages[1].is_error = true;
        let failed = session.items();
        assert_eq!(
            failed[0].command.as_deref(),
            Some(crate::core::session::tool_command(name, &args).as_str())
        );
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
#[tokio::test]
async fn workspace_snapshots_survive_resume_and_rewind_without_rewriting_history() {
    use crate::core::session::WorkspaceChange;
    let home = tempfile::tempdir().unwrap();
    let mut session = fixture();
    session.sync_workspace("/tmp".into(), Some("main".into()));
    assert!(session.context_changes.is_empty());
    session.messages.push(Message::user("first".into()));
    session.messages.push(Message::assistant());
    session.sync_workspace("/tmp".into(), Some("feature".into()));
    assert_eq!(session.git_branch_at(1), Some("main"));
    assert_eq!(session.git_branch_at(2), Some("feature"));
    let changes = session.context_changes.len();
    session.sync_workspace("/tmp".into(), Some("feature".into()));
    assert_eq!(session.context_changes.len(), changes);
    session.messages.push(Message::user("second".into()));
    session.sync_workspace("/worktree".into(), None);
    session.workspace_changes.push(WorkspaceChange {
        at: 3,
        from: "/tmp".into(),
        to: "/worktree".into(),
        baseline: "commit".into(),
    });
    session.messages.push(Message::assistant());
    assert_eq!(session.cwd_at(2), "/tmp");
    assert_eq!(session.cwd_at(3), "/worktree");
    assert_eq!(session.git_branch_at(2), Some("feature"));
    assert_eq!(session.git_branch_at(3), None);
    let store = Store::new(home.path(), std::path::Path::new("/tmp"));
    store.save(&session).await.unwrap();
    let mut restored = store.load(Some(&session.id)).await.unwrap().unwrap();
    assert_eq!(restored.cwd_at(0), "/tmp");
    assert_eq!(restored.git_branch_at(0), Some("main"));
    assert_eq!(restored.cwd_at(3), "/worktree");
    assert_eq!(restored.git_branch_at(3), None);
    restored.rewind_to(2);
    assert_eq!(restored.cwd, "/worktree");
    assert_eq!(restored.git_branch, None);
    assert_eq!(restored.cwd_at(1), "/tmp");
    assert_eq!(restored.git_branch_at(1), Some("main"));
    assert_eq!(restored.cwd_at(2), "/worktree");
    assert_eq!(restored.git_branch_at(2), None);
    assert!(restored.workspace_changes.is_empty());
    let changes = restored.context_changes.len();
    restored.rewind_to(2);
    assert_eq!(restored.context_changes.len(), changes);
    restored.rewind_to(0);
    assert_eq!(restored.cwd_at(0), "/worktree");
    assert_eq!(restored.git_branch_at(0), None);
    restored.sync_workspace("/worktree".into(), Some("after-rewind".into()));
    assert_eq!(restored.git_branch_at(0), Some("after-rewind"));
}

#[test]
fn legacy_workspace_history_keeps_known_directories_without_inventing_branches() {
    use crate::core::session::WorkspaceChange;
    let mut session = fixture();
    session.messages = vec![
        Message::user("first".into()),
        Message::assistant(),
        Message::user("second".into()),
        Message::assistant(),
    ]
    .into();
    session.cwd = "/worktree".into();
    session.git_branch = Some("current".into());
    session.workspace_changes.push(WorkspaceChange {
        at: 2,
        from: "/tmp".into(),
        to: "/worktree".into(),
        baseline: "commit".into(),
    });
    let mut document = serde_json::to_value(&session).unwrap();
    document
        .as_object_mut()
        .unwrap()
        .shift_remove("initial_workspace");
    let mut session: Session = serde_json::from_value(document).unwrap();
    session.sync_workspace(session.cwd.clone(), session.git_branch.clone());
    assert_eq!(session.cwd_at(0), "/tmp");
    assert_eq!(session.cwd_at(2), "/worktree");
    assert_eq!(session.git_branch_at(0), None);
    assert_eq!(session.git_branch_at(2), None);
    assert_eq!(session.git_branch_at(4), Some("current"));
    assert!(session.workspace_context_at(0).is_empty());
    assert!(session.workspace_context_at(2).contains("commit"));
    assert_eq!(session.context_changes.len(), 1);
    session.sync_workspace(session.cwd.clone(), session.git_branch.clone());
    assert_eq!(session.context_changes.len(), 1);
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
        serde_json::from_str(include_str!("../../../tests/fixtures/models.json")).unwrap();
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
    let mut declarations = tools::definitions();
    declarations[0].description = "Updated description".into();
    session.sync_tools(declarations);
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
    assert_ne!(session.tools_at(2)[0].description, "Updated description");
    assert_eq!(session.tools_at(3)[0].description, "Updated description");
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
