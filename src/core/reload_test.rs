use super::super::{config, session::Store};
use super::*;
use std::{path::Path, time::Duration};
#[cfg(unix)]
#[path = "reload_mcp_test.rs"]
mod mcp_test;

async fn read(home: &Path, name: &str) -> Value {
    serde_json::from_slice(
        &tokio::fs::read(home.join(".config/sparrow").join(name))
            .await
            .unwrap(),
    )
    .unwrap()
}
async fn write(home: &Path, name: &str, value: &Value) {
    tokio::fs::write(
        home.join(".config/sparrow").join(name),
        serde_json::to_vec(value).unwrap(),
    )
    .await
    .unwrap();
}
async fn reload(service: &Service) {
    service.call("agent.reload", json!({})).await.unwrap();
}

#[tokio::test]
async fn reload_preserves_session_history_activity_and_updates_models_mcp_and_instructions() {
    let (home, service, mock, server) = fixture("plain", json!({"*":"allow"})).await;
    prompt_and_wait(&service, "first user message").await;
    service.call("thinking.cycle", json!({})).await.unwrap();
    let before = state(&service).await;
    let store = Store::new(home.path(), home.path());
    let saved = store.load(None).await.unwrap().unwrap();
    let mut models = read(home.path(), "models.json").await;
    models["providers"]["test"]["models"][0]["name"] = json!("Reloaded model");
    models["providers"]["test"]["models"][0]["contextWindow"] = json!(200000);
    models["providers"]["test"]["models"][0]["reasoning"] = json!(false);
    write(home.path(), "models.json", &models).await;
    write(
        home.path(),
        "mcp.json",
        &json!({"mcpServers":{"fresh":{"command":"must-not-start-during-reload"}}}),
    )
    .await;
    tokio::fs::write(
        home.path().join(".config/sparrow/AGENTS.md"),
        "new global instructions",
    )
    .await
    .unwrap();
    tokio::fs::write(home.path().join("AGENTS.md"), "new project instructions")
        .await
        .unwrap();
    reload(&service).await;
    let after = state(&service).await;
    assert_eq!(after.session_id, before.session_id);
    assert_eq!(after.items, before.items);
    assert_eq!(after.context_tokens, before.context_tokens);
    assert_eq!(after.error, before.error);
    assert_eq!(after.model_name, "Reloaded model");
    assert_eq!(after.thinking_level, "off");
    assert_eq!(after.context_window, 200000);
    assert_eq!(after.mcp_servers[0].name, "fresh");
    assert_eq!(
        after.mcp_servers[0].status,
        crate::protocol::McpStatus::NotConnected
    );
    let restored = store.load(None).await.unwrap().unwrap();
    assert_eq!(restored.last_activity_at(), saved.last_activity_at());
    assert_eq!(restored.title, saved.title);
    assert_eq!(restored.summary, saved.summary);
    assert_eq!(restored.first_kept, saved.first_kept);
    assert!(restored.instructions.contains("new global instructions"));
    assert!(restored.instructions.contains("new project instructions"));
    assert_eq!(mock.count.load(std::sync::atomic::Ordering::Relaxed), 1);
    prompt_and_wait(&service, "second message").await;
    let requests = mock.requests.lock().await;
    assert!(
        requests[1]["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("new project instructions")
    );
    drop(requests);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn reload_falls_back_when_current_or_default_models_and_providers_disappear() {
    let (home, service, mock, server) = fixture("plain", json!({"*":"allow"})).await;
    prompt_and_wait(&service, "keep this conversation").await;
    let original = state(&service).await;
    let mut cfg = read(home.path(), "config.json").await;
    cfg["defaultProvider"] = json!("replacement");
    cfg["defaultModel"] = json!("second");
    cfg["defaultThinkingLevel"] = json!("unknown");
    cfg["auxiliaryModel"] = json!("test/model/medium");
    let mut provider = read(home.path(), "models.json").await["providers"]["test"].clone();
    provider["models"] = json!([
        {"id":"first","name":"First replacement","reasoning":true,"contextWindow":100000,"maxTokens":4096},
        {"id":"second","name":"Configured default","reasoning":true,"contextWindow":100000,"maxTokens":4096}
    ]);
    write(home.path(), "config.json", &cfg).await;
    write(
        home.path(),
        "models.json",
        &json!({"providers":{"replacement":provider}}),
    )
    .await;
    reload(&service).await;
    assert_eq!(state(&service).await.model_name, "Configured default");
    assert_eq!(state(&service).await.thinking_level, "off");
    // A new valid default must not override an existing, still-valid live selection.
    cfg["defaultModel"] = json!("first");
    write(home.path(), "config.json", &cfg).await;
    reload(&service).await;
    assert_eq!(state(&service).await.model_name, "Configured default");
    provider["models"].as_array_mut().unwrap().pop();
    cfg["defaultModel"] = json!("missing");
    write(home.path(), "config.json", &cfg).await;
    write(
        home.path(),
        "models.json",
        &json!({"providers":{"replacement":provider}}),
    )
    .await;
    reload(&service).await;
    assert_eq!(state(&service).await.model_name, "First replacement");
    let mut empty = provider.clone();
    empty["models"] = json!([]);
    write(
        home.path(),
        "models.json",
        &json!({"providers":{"replacement":empty,"another":provider}}),
    )
    .await;
    reload(&service).await;
    let saved = Store::new(home.path(), home.path())
        .load(None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.provider, "another");
    assert_eq!(saved.model, "first");
    assert_eq!(state(&service).await.session_id, original.session_id);
    assert_eq!(state(&service).await.items, original.items);
    assert_eq!(
        mock.count.load(std::sync::atomic::Ordering::Relaxed),
        1,
        "missing auxiliary model must be disabled, not retargeted"
    );
    let bytes = serde_json::to_vec(&cfg).unwrap();
    assert_eq!(
        tokio::fs::read(home.path().join(".config/sparrow/config.json"))
            .await
            .unwrap(),
        bytes,
        "fallback must not rewrite user configuration"
    );
    service.close().await.unwrap();
    let resumed = Service::new(home.path().into(), home.path().into()).unwrap();
    resumed
        .call("agent.initialize", json!({"resume":true}))
        .await
        .unwrap();
    assert_eq!(state(&resumed).await.session_id, original.session_id);
    assert_eq!(state(&resumed).await.model_name, "First replacement");
    assert_eq!(state(&resumed).await.items, original.items);
    resumed.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn reload_thinking_falls_back_through_per_model_default_global_default_off_and_available_level()
 {
    let (home, service, _, server) = fixture("plain", json!({"*":"allow"})).await;
    let mut models = read(home.path(), "models.json").await;
    let mut cfg = read(home.path(), "config.json").await;
    cfg["defaultThinkingLevel"] = json!("deep");
    cfg["modelThinkingLevels"] = json!({"test/model":"fast"});
    models["providers"]["test"]["models"][0]["thinkingLevelMap"] =
        json!({"fast":"off","deep":"high"});
    write(home.path(), "config.json", &cfg).await;
    write(home.path(), "models.json", &models).await;
    reload(&service).await;
    assert_eq!(state(&service).await.thinking_level, "fast");
    models["providers"]["test"]["models"][0]["thinkingLevelMap"] =
        json!({"quick":"off","deep":"high"});
    write(home.path(), "models.json", &models).await;
    reload(&service).await;
    assert_eq!(state(&service).await.thinking_level, "deep");
    cfg["defaultThinkingLevel"] = json!("missing");
    models["providers"]["test"]["models"][0]["thinkingLevelMap"] =
        json!({"quick":"off","other":"high"});
    write(home.path(), "config.json", &cfg).await;
    write(home.path(), "models.json", &models).await;
    reload(&service).await;
    assert_eq!(state(&service).await.thinking_level, "quick");
    models["providers"]["test"]["models"][0]["thinkingLevelMap"] = json!({"only":"high"});
    write(home.path(), "models.json", &models).await;
    reload(&service).await;
    assert_eq!(state(&service).await.thinking_level, "only");
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn reload_enabling_auxiliary_model_generates_title_without_starting_a_conversation_turn() {
    let (home, service, mock, server) = fixture("plain", json!({"*":"allow"})).await;
    prompt_and_wait(&service, "first user").await;
    let before = state(&service).await;
    let mut cfg = read(home.path(), "config.json").await;
    cfg["auxiliaryModel"] = json!("test/model");
    write(home.path(), "config.json", &cfg).await;
    reload(&service).await;
    let store = Store::new(home.path(), home.path());
    let title = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(title) = store.load(None).await.unwrap().unwrap().title {
                break title;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
    // The shared mock returns "summary" for any tool-free request, including titles.
    assert_eq!(title, "summary");
    assert_eq!(mock.count.load(std::sync::atomic::Ordering::Relaxed), 2);
    let after = state(&service).await;
    assert_eq!(after.session_id, before.session_id);
    assert_eq!(after.items, before.items);
    assert!(!after.busy);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn invalid_reload_keeps_old_configuration_and_snapshot_untouched() {
    let (home, service, _, server) = fixture("plain", json!({"*":"allow"})).await;
    prompt_and_wait(&service, "original").await;
    let before = state(&service).await;
    let store = Store::new(home.path(), home.path());
    let saved = serde_json::to_value(store.load(None).await.unwrap().unwrap()).unwrap();
    let cfg = read(home.path(), "config.json").await;
    let models = read(home.path(), "models.json").await;
    for (file, value) in [
        ("config.json", "{".to_string()),
        ("config.json", json!({"permissionTimeoutMs":0}).to_string()),
        (
            "config.json",
            json!({"auxiliaryModel":"invalid"}).to_string(),
        ),
        ("models.json", json!({"providers":{}}).to_string()),
        ("mcp.json", "{".to_string()),
        (
            "mcp.json",
            json!({"mcpServers":{"bad":{"command":"bash","url":"http://localhost/"}}}).to_string(),
        ),
    ] {
        write(home.path(), "config.json", &cfg).await;
        write(home.path(), "models.json", &models).await;
        write(home.path(), "mcp.json", &json!({})).await;
        let path = home.path().join(".config/sparrow").join(file);
        tokio::fs::write(&path, &value).await.unwrap();
        assert!(service.call("agent.reload", json!({})).await.is_err());
        assert_eq!(tokio::fs::read_to_string(path).await.unwrap(), value);
        let after = state(&service).await;
        assert_eq!(after.session_id, before.session_id);
        assert_eq!(after.items, before.items);
        assert_eq!(after.model_name, before.model_name);
        assert_eq!(after.thinking_level, before.thinking_level);
        assert_eq!(after.revision, before.revision);
        assert_eq!(
            serde_json::to_value(store.load(None).await.unwrap().unwrap()).unwrap(),
            saved
        );
    }
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn reload_is_rejected_while_waiting_for_permission_and_clears_old_session_grants_when_idle() {
    let (home, service, _, server) = fixture("repeated-tool", json!({"*":"ask"})).await;
    service
        .call("agent.prompt", json!({"text":"first"}))
        .await
        .unwrap();
    let pending = wait_permission(&service).await;
    assert!(
        service
            .call("agent.reload", json!({}))
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("active operation")
    );
    assert_eq!(
        state(&service).await.permission_request.unwrap().id,
        pending.id
    );
    service
        .call(
            "permission.respond",
            json!({"id":pending.id,"decision":"allow_session"}),
        )
        .await
        .unwrap();
    wait_idle(&service).await;
    let mut cfg = read(home.path(), "config.json").await;
    cfg["permissionTimeoutMs"] = json!(5000);
    cfg["agent"] = json!({"requestTimeoutMs":5000});
    write(home.path(), "config.json", &cfg).await;
    reload(&service).await;
    service
        .call("agent.prompt", json!({"text":"second"}))
        .await
        .unwrap();
    let pending = wait_permission(&service).await;
    service
        .call(
            "permission.respond",
            json!({"id":pending.id,"decision":"deny"}),
        )
        .await
        .unwrap();
    wait_idle(&service).await;
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn dropping_reload_caller_does_not_cancel_the_owned_reload_operation() {
    let (home, service, _, server) = fixture("plain", json!({"*":"allow"})).await;
    let mut models = read(home.path(), "models.json").await;
    models["providers"]["test"]["models"][0]["name"] = json!("Reload survived disconnect");
    write(home.path(), "models.json", &models).await;
    let mut changes = service.subscribe();
    {
        let mut request = Box::pin(service.call("agent.reload", json!({})));
        assert!(futures_util::poll!(request.as_mut()).is_pending());
    }
    tokio::time::timeout(Duration::from_secs(3), async {
        while state(&service).await.model_name != "Reload survived disconnect" {
            changes.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn reload_missing_files_uses_defaults_without_recreating_files_and_auxiliary_thinking_falls_back_off()
 {
    let home = tempfile::tempdir().unwrap();
    let (cfg, _) = config::reload(home.path()).await.unwrap();
    assert_eq!(cfg.default_provider, "deepseek");
    assert!(!home.path().join(".config").exists());
    config::load(home.path()).await.unwrap();
    let mut models = read(home.path(), "models.json").await;
    models["providers"]["deepseek"]["models"][0]["reasoning"] = json!(false);
    write(home.path(), "models.json", &models).await;
    let cfg = json!({"auxiliaryModel":"deepseek/deepseek-flash/medium"});
    write(home.path(), "config.json", &cfg).await;
    let (effective, models) = config::reload(home.path()).await.unwrap();
    assert_eq!(
        models
            .auxiliary_selection(&effective)
            .unwrap()
            .unwrap()
            .thinking,
        "off"
    );
    assert_eq!(read(home.path(), "config.json").await, cfg);
}
