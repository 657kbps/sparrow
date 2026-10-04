use super::*;

#[tokio::test]
async fn incomplete_tool_responses_never_execute_or_continue() {
    for mode in [
        "tool-length",
        "tool-filtered",
        "tool-missing-finish",
        "tool-invalid-finish",
        "json-tool-length",
        "json-tool-filtered",
        "json-tool-missing-finish",
        "json-tool-invalid-finish",
    ] {
        let (home, service, mock, server) = fixture(mode, json!({"*":"allow"})).await;
        service
            .call("agent.prompt", json!({"text":"create file"}))
            .await
            .unwrap();
        wait_idle(&service).await;
        let snapshot = state(&service).await;
        assert!(snapshot.error.is_some(), "{mode}");
        assert!(snapshot.permission_request.is_none(), "{mode}");
        assert!(!home.path().join("created.txt").exists(), "{mode}");
        assert_eq!(
            mock.count.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "{mode}"
        );
        assert!(
            snapshot.items.iter().any(|item| {
                item.tool_name.as_deref() == Some("write")
                    && item.status.as_deref() == Some("error")
                    && item.output.as_deref() == Some("Tool execution interrupted")
            }),
            "{mode}"
        );
        let saved = super::super::session::Store::new(home.path(), home.path())
            .load(None)
            .await
            .unwrap()
            .unwrap();
        assert!(!saved.first_reply_complete, "{mode}");
        assert_eq!(saved.messages[1].tokens, None, "{mode}");
        assert!(saved.messages[1].context_usage.is_none(), "{mode}");
        assert!(saved.messages[2].is_error, "{mode}");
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
        "json-text-length",
        "json-text-filtered",
        "json-text-missing-finish",
        "json-text-invalid-finish",
    ] {
        let (home, service, mock, server) = fixture(mode, json!({"*":"allow"})).await;
        service
            .call("agent.prompt", json!({"text":"reply"}))
            .await
            .unwrap();
        wait_idle(&service).await;
        assert!(state(&service).await.error.is_some(), "{mode}");
        assert_eq!(
            mock.count.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "{mode}"
        );
        let saved = super::super::session::Store::new(home.path(), home.path())
            .load(None)
            .await
            .unwrap()
            .unwrap();
        assert!(!saved.first_reply_complete, "{mode}");
        assert_eq!(saved.messages[1].tokens, None, "{mode}");
        assert!(saved.messages[1].context_usage.is_none(), "{mode}");
        service.close().await.unwrap();
        server.abort();
        let _ = server.await;
    }
}

#[tokio::test]
async fn normally_finished_json_tool_responses_still_execute() {
    let (home, service, mock, server) = fixture("json-tool", json!({"*":"allow"})).await;
    service
        .call("agent.prompt", json!({"text":"create file"}))
        .await
        .unwrap();
    wait_idle(&service).await;
    assert_eq!(state(&service).await.error, None);
    assert_eq!(mock.count.load(std::sync::atomic::Ordering::Relaxed), 2);
    assert_eq!(
        tokio::fs::read_to_string(home.path().join("created.txt"))
            .await
            .unwrap(),
        "hello"
    );
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}
