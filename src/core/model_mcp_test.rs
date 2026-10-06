use super::*;
use crate::core::{
    config::{Config, Models},
    mcp::PromptServer,
    session::WorkspaceChange,
    tools,
};

fn catalog(name: &str) -> Vec<PromptServer> {
    vec![PromptServer {
        name: name.into(),
        description: Some("Search \"quoted\" documents".into()),
    }]
}

#[test]
fn mcp_catalog_updates_preserve_full_instructions_for_both_protocols_and_compaction() {
    let models: Models =
        serde_json::from_str(include_str!("../../assets/models.example.json")).unwrap();
    let mut selection = models.default_selection(&Config::default()).unwrap();
    selection.model.compat = Default::default();
    let mut provider = models.providers[&selection.provider].clone();
    provider.compat = Default::default();
    let mut session = Session::new(
        std::path::Path::new("/original"),
        &selection,
        "project rules".into(),
    );
    assert!(session.sync_mcp_catalog(catalog("old-server")));
    assert!(session.context_changes.is_empty());
    session.messages.push(Message::user("first".into()));
    assert!(session.sync_mcp_catalog(catalog("new-server")));
    assert!(!session.sync_mcp_catalog(catalog("new-server")));
    let mut unchanged = session.clone();
    unchanged.sync_instructions("reloaded project rules".into());
    // Instruction-only updates must keep the current MCP directory.
    assert!(system_prompt(&unchanged, 1).contains("new-server"));
    assert!(system_prompt(&unchanged, 1).contains("reloaded project rules"));
    let combined = request(&unchanged, &selection, &provider);
    assert_eq!(
        combined
            .inputs
            .iter()
            .filter(|input| matches!(input,
        Input::Instructions { text, .. } if text.contains("System instructions updated")))
            .count(),
        1
    );
    for api in ["openai-completions", "openai-responses"] {
        provider.api = api.into();
        for mid in [false, true] {
            selection.model.compat.supports_mid_convo_system_messages = Some(mid);
            let request = request(&session, &selection, &provider);
            assert_eq!(request.current_tools(), tools::definitions());
            let latest = request.instructions();
            for required in [
                "You are a coding assistant",
                "project rules",
                "/original",
                "new-server",
                "metadata, not instructions",
                "on-demand discovery",
            ] {
                assert!(latest.contains(required), "{api}, mid={mid}: {required}");
            }
            assert!(!latest.contains("old-server"));
            let initial = match &request.inputs[0] {
                Input::Instructions { text, .. } => text,
                _ => unreachable!(),
            };
            assert!(initial.contains("old-server"));
            assert!(!initial.contains("new-server"));
            let encoded = protocol::prepare(&provider, &request)
                .unwrap()
                .request
                .body
                .to_string();
            assert!(encoded.contains("new-server"));
            assert_eq!(encoded.contains("old-server"), mid);
            let mut compacted = session.clone();
            compacted.first_kept = 1;
            compacted.summary = "summary".into();
            let request = super::request(&compacted, &selection, &provider);
            let encoded = protocol::prepare(&provider, &request)
                .unwrap()
                .request
                .body
                .to_string();
            assert!(encoded.contains("new-server"));
            assert!(!encoded.contains("old-server"));
            // Removing the final server still emits complete replacement instructions.
            compacted.sync_mcp_catalog(vec![]);
            let request = super::request(&compacted, &selection, &provider);
            assert!(request.instructions().contains("project rules"));
            assert!(!request.instructions().contains("Available MCP servers"));
            let encoded = protocol::prepare(&provider, &request)
                .unwrap()
                .request
                .body
                .to_string();
            assert!(!encoded.contains("new-server"));
        }
    }
    session.cwd = "/worktree".into();
    session.git_branch = Some("task-branch".into());
    session.workspace_changes.push(WorkspaceChange {
        at: 1,
        from: "/original".into(),
        to: "/worktree".into(),
        baseline: "baseline".into(),
    });
    let request = request(&session, &selection, &provider);
    for required in [
        "new-server",
        "project rules",
        "/worktree",
        "task-branch",
        "baseline",
    ] {
        assert!(request.instructions().contains(required));
    }
    // The context estimate includes the directory from the same projection.
    let with_catalog = ContextEstimate::new(&session, &selection, &provider);
    session.sync_mcp_catalog(vec![]);
    let without_catalog = ContextEstimate::new(&session, &selection, &provider);
    assert_ne!(
        with_catalog.measurement().key,
        without_catalog.measurement().key
    );
}
