use super::*;

#[tokio::test]
async fn incomplete_tool_responses_never_execute_without_completion() {
    for mode in [
        "tool-length",
        "tool-filtered",
        "tool-missing-finish",
        "tool-invalid-finish",
    ] {
        let (home, service, mock, server) = fixture(mode, json!({"*":"allow"})).await;
        service
            .call("agent.prompt", json!({"text":"create file"}))
            .await
            .unwrap();
        wait_idle(&service).await;
        let snapshot = state(&service).await;
        assert!(snapshot.error.is_some(), "{mode}");
        assert!(snapshot.permission_request.is_none());
        assert!(!home.path().join("created.txt").exists());
        let missing = mode.ends_with("missing-finish");
        assert_eq!(
            mock.count.load(std::sync::atomic::Ordering::Relaxed),
            if missing { 4 } else { 1 }
        );
        // Abandoned or malformed calls never become executable durable intentions.
        let saved = super::super::session::Store::new(home.path(), home.path())
            .load(None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.messages.len(), 2);
        assert!(saved.messages[1].calls.is_empty());
        if missing {
            let requests = mock.requests.lock().await;
            assert!(requests.windows(2).all(|pair| pair[0] == pair[1]));
        }
        service.close().await.unwrap();
        server.abort();
        let _ = server.await;
    }
}
#[tokio::test]
async fn incomplete_text_responses_are_not_successful_turns() {
    for mode in [
        "text-length",
        "text-filtered",
        "text-missing-finish",
        "text-invalid-finish",
    ] {
        let (home, service, _, server) = fixture(mode, json!({"*":"allow"})).await;
        service
            .call("agent.prompt", json!({"text":"reply"}))
            .await
            .unwrap();
        wait_idle(&service).await;
        assert!(state(&service).await.error.is_some(), "{mode}");
        let saved = super::super::session::Store::new(home.path(), home.path())
            .load(None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.messages[1].tokens, None);
        assert!(saved.messages[1].context_usage.is_none());
        service.close().await.unwrap();
        server.abort();
        let _ = server.await;
    }
}
#[tokio::test]
async fn legacy_finish_reason_opt_out_is_ignored_without_rewriting_config() {
    let (home, service, _, server) = fixture("text-length", json!({"*":"allow"})).await;
    let path = home.path().join(".config/sparrow/models.json");
    let mut models: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    models["providers"]["test"]["compat"] = json!({"supportsFinishReason":false});
    let bytes = serde_json::to_vec(&models).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    service.call("agent.reload", json!({})).await.unwrap();
    assert_eq!(std::fs::read(path).unwrap(), bytes);
    // Ignoring the legacy flag must not disable completion validation.
    service
        .call("agent.prompt", json!({"text":"reply"}))
        .await
        .unwrap();
    wait_idle(&service).await;
    assert!(state(&service).await.error.is_some());
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}
#[tokio::test]
async fn json_reply_to_streaming_request_is_rejected_before_tools() {
    let (home, service, _, server) = fixture("json-tool", json!({"*":"allow"})).await;
    service
        .call("agent.prompt", json!({"text":"create file"}))
        .await
        .unwrap();
    wait_idle(&service).await;
    assert!(state(&service).await.error.is_some());
    assert!(!home.path().join("created.txt").exists());
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}
