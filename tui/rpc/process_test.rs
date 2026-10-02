use super::*;
use crate::{runtime::Options, testing::TestDirectory};
use clap::Parser;
use serde_json::Value;

#[tokio::test]
async fn each_default_start_creates_a_new_session_and_resume_is_explicit() {
    let home = TestDirectory::new();
    let mut models: Value =
        serde_json::from_str(include_str!("../../docs/models.example.json")).unwrap();
    models["providers"]["openai"]["baseUrl"] = json!("http://127.0.0.1:9/v1");
    std::fs::create_dir_all(home.0.join(".config/sparrow")).unwrap();
    std::fs::write(
        home.0.join(".config/sparrow/models.json"),
        models.to_string(),
    )
    .unwrap();
    let mut session_ids = Vec::new();
    for _ in 0..2 {
        let options = Options::try_parse_from(["sparrow"]).unwrap();
        let mut core = CoreProcess::start_for_test(Path::new(env!("CARGO_MANIFEST_DIR")), &home.0)
            .await
            .unwrap();
        let state = core.initialize(options.resume_session()).await.unwrap();
        assert!(state.items.is_empty());
        session_ids.push(state.session_id);
        let _: AgentState = core
            .client
            .call("agent.prompt", json!({"text":"Remember this"}))
            .await
            .unwrap();
        let _: AgentState = core.client.call("agent.cancel", json!({})).await.unwrap();
        core.stop().await;
    }
    assert_ne!(session_ids[0], session_ids[1]);
    let options = Options::try_parse_from(["sparrow", "--resume"]).unwrap();
    let mut core = CoreProcess::start_for_test(Path::new(env!("CARGO_MANIFEST_DIR")), &home.0)
        .await
        .unwrap();
    let resumed = core.initialize(options.resume_session()).await.unwrap();
    assert_eq!(resumed.session_id, session_ids[1]);
    core.stop().await;
    let directory = std::fs::read_dir(home.0.join(".local/share/sparrow/sessions"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    for id in session_ids {
        assert!(directory.join(format!("{id}.json")).is_file());
    }
}

#[tokio::test]
async fn requests_all_display_data_from_core_and_stops_on_parent_eof() {
    let home = TestDirectory::new();
    let configuration = home.0.join(".config/sparrow");
    std::fs::create_dir_all(&configuration).unwrap();
    std::fs::write(
        configuration.join("config.json"),
        r#"{"version":1,"ui":{"thinkingMaxLines":3,"toolMaxLines":4}}"#,
    )
    .unwrap();
    assert!(!configuration.join("models.json").exists());
    let mut core = CoreProcess::start_for_test(Path::new(env!("CARGO_MANIFEST_DIR")), &home.0)
        .await
        .unwrap();
    let state = core.initialize(false).await.unwrap();
    assert!(!state.busy);
    assert!(state.items.is_empty());
    assert_eq!(state.model_name, "GPT-4.1");
    assert_eq!(
        state.cwd,
        std::env::current_dir()
            .unwrap()
            .canonicalize()
            .unwrap()
            .to_str()
            .unwrap()
    );
    assert_eq!(state.ui.thinking_max_lines, 3);
    assert_eq!(state.ui.tool_max_lines, 4);
    assert!(configuration.join("models.json").is_file());
    let next: AgentState = core.client.call("session.new", json!({})).await.unwrap();
    assert_ne!(state.session_id, next.session_id);
    assert_eq!(next.ui.tool_max_lines, 4);
    core.stop().await;
    assert!(core.child.try_wait().unwrap().unwrap().success());
    for entry in std::fs::read_dir(home.0.join("logs")).unwrap() {
        let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
        assert!(!text.contains("test-key"));
        let records: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(records.iter().all(|record| record["component"] == "core"));
        assert!(
            records
                .iter()
                .any(|record| record["message"] == "Agent session ready")
        );
    }
}

#[tokio::test]
async fn cycles_models_lists_titles_and_resumes_the_selected_snapshot_through_rpc() {
    use crate::protocol::SessionSummary;
    let home = TestDirectory::new();
    let configuration = home.0.join(".config/sparrow");
    std::fs::create_dir_all(&configuration).unwrap();
    let mut models: Value =
        serde_json::from_str(include_str!("../../docs/models.example.json")).unwrap();
    let entries = models["providers"]["openai"]["models"]
        .as_array_mut()
        .unwrap();
    let mut second = entries[0].clone();
    second["id"] = json!("second");
    second["name"] = json!("Second Model");
    entries.push(second);
    models["providers"]["openai"]["baseUrl"] = json!("http://127.0.0.1:9/v1");
    std::fs::write(configuration.join("models.json"), models.to_string()).unwrap();
    let mut core = CoreProcess::start_for_test(Path::new(env!("CARGO_MANIFEST_DIR")), &home.0)
        .await
        .unwrap();
    let initial = core.initialize(false).await.unwrap();
    assert!(!home.0.join(".local/share/sparrow/sessions").exists());
    let _: AgentState = core
        .client
        .call("agent.prompt", json!({"text":"First message"}))
        .await
        .unwrap();
    let _: AgentState = core.client.call("agent.cancel", json!({})).await.unwrap();
    let selected: AgentState = core.client.call("model.cycle", json!({})).await.unwrap();
    assert_eq!(selected.model_name, "Second Model");
    let thinking: AgentState = core.client.call("thinking.cycle", json!({})).await.unwrap();
    assert_eq!(thinking.thinking_level, "off");
    let fresh: AgentState = core.client.call("session.new", json!({})).await.unwrap();
    assert_eq!(fresh.model_name, "Second Model");
    let catalog: Vec<SessionSummary> = core.client.call("session.list", json!({})).await.unwrap();
    assert_eq!(
        catalog
            .iter()
            .find(|entry| entry.id == initial.session_id)
            .unwrap()
            .title,
        "First message"
    );
    let resumed: AgentState = core
        .client
        .call("session.resume", json!({"id":initial.session_id}))
        .await
        .unwrap();
    assert_eq!(resumed.session_id, initial.session_id);
    // Replacing the session flushes its live selection, rather than silently losing it.
    assert_eq!(resumed.model_name, selected.model_name);
    assert_eq!(resumed.items[0].text, "First message");
    assert!(
        core.client
            .call::<AgentState>("session.resume", json!({"id":"../escape"}))
            .await
            .is_err()
    );
    let current: AgentState = core.client.call("agent.state", json!({})).await.unwrap();
    assert_eq!(current.session_id, initial.session_id);
    core.stop().await;
}

#[tokio::test]
async fn reports_invalid_core_configuration_without_local_parsing() {
    let home = TestDirectory::new();
    let directory = home.0.join(".config/sparrow");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("config.json"), r#"{"version":999}"#).unwrap();
    let mut core = CoreProcess::start_for_test(Path::new(env!("CARGO_MANIFEST_DIR")), &home.0)
        .await
        .unwrap();
    let error = core.initialize(false).await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Unsupported configuration version")
    );
    core.stop().await;
    assert_eq!(
        std::fs::read_to_string(directory.join("config.json")).unwrap(),
        r#"{"version":999}"#
    );
}
