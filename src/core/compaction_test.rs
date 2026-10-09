use super::*;
use crate::core::{
    config,
    model::{self, ContextEstimate},
    session::{Message, Session, Store, ToolCall, now},
};

#[tokio::test]
async fn automatic_compaction_and_output_budget_use_measured_input_after_resume() {
    for (total_tokens, should_compact) in [(313_966, false), (367_700, true)] {
        let (home, service, mock, server) = fixture("normal", json!({"*":"allow"})).await;
        service.close().await.unwrap();
        let (mut config, mut models) = config::load(home.path()).await.unwrap();
        config.compaction.reserve_tokens = 16_384;
        config.compaction.keep_recent_tokens = 20_000;
        let model = &mut models.providers.get_mut("test").unwrap().models[0];
        model.context_window = 384_000;
        model.max_tokens = 100_000;
        for (file, value) in [
            ("config.json", serde_json::to_value(&config).unwrap()),
            ("models.json", serde_json::to_value(&models).unwrap()),
        ] {
            tokio::fs::write(
                home.path().join(".config/sparrow").join(file),
                serde_json::to_vec(&value).unwrap(),
            )
            .await
            .unwrap();
        }
        let selection = models.default_selection(&config).unwrap();
        let provider = &models.providers["test"];
        let mut saved = Session::new(home.path(), &selection, String::new());
        // pi needs a cut point before the oversized prompt: a kept suffix that
        // starts at the first message cannot be summarized.
        saved.messages.push(Message::user("start".into()));
        saved.messages.push(Message {
            text: "ok".into(),
            finished_at: Some(now()),
            ..Message::assistant()
        });
        saved.messages.push(Message::user("code".repeat(275_000)));
        let mut usage = ContextEstimate::new(&saved, &selection, provider).measurement();
        usage.prompt_tokens = total_tokens - 10;
        saved.messages.push(Message {
            text: "answer".into(),
            tokens: Some(total_tokens),
            context_usage: Some(usage),
            finished_at: Some(now()),
            ..Message::assistant()
        });
        let store = Store::new(home.path(), home.path());
        store.save(&saved).await.unwrap();
        let service = Service::new(home.path().into(), home.path().into()).unwrap();
        initialize(&service).await;
        service
            .call("session.resume", json!({"id":saved.id}))
            .await
            .unwrap();
        saved.messages.push(Message::user("continue".into()));
        let estimate = ContextEstimate::new(&saved, &selection, provider).tokens();
        assert_eq!(estimate >= 384_000 - 16_384, should_compact);
        prompt_and_wait(&service, "continue").await;
        let snapshot = state(&service).await;
        assert_eq!(
            snapshot
                .items
                .iter()
                .any(|i| i.status.as_deref() == Some("compacted")),
            should_compact
        );
        let requests = mock.requests.lock().await;
        assert_eq!(requests.len(), if should_compact { 2 } else { 1 });
        if should_compact {
            assert!(requests[0].get("tools").is_none());
            assert!(requests[1]["messages"].as_array().unwrap().iter().any(|m| {
                message_text(&m["content"]).contains("compacted into the following summary")
            }));
        } else {
            assert_eq!(requests[0]["max_tokens"], 384_000 - estimate);
            assert!(requests[0]["max_tokens"].as_u64().unwrap() > 69_000);
        }
        drop(requests);
        // The resumed turn persists the new request's own input usage, not summary usage.
        let saved = store.load(Some(&saved.id)).await.unwrap().unwrap();
        assert_eq!(
            saved
                .messages
                .last()
                .unwrap()
                .context_usage
                .as_ref()
                .unwrap()
                .prompt_tokens,
            30
        );
        service.close().await.unwrap();
        server.abort();
        let _ = server.await;
    }
}

#[tokio::test]
async fn thinking_only_reload_keeps_measured_input_and_skips_automatic_compaction() {
    let (home, service, mock, server) = fixture("normal", json!({"*":"allow"})).await;
    service.close().await.unwrap();
    let (mut config, mut models) = config::load(home.path()).await.unwrap();
    config.compaction.reserve_tokens = 16_384;
    config.compaction.keep_recent_tokens = 20_000;
    let model = &mut models.providers.get_mut("test").unwrap().models[0];
    model.context_window = 384_000;
    model.max_tokens = 100_000;
    for (file, value) in [
        ("config.json", serde_json::to_value(&config).unwrap()),
        ("models.json", serde_json::to_value(&models).unwrap()),
    ] {
        tokio::fs::write(
            home.path().join(".config/sparrow").join(file),
            serde_json::to_vec(&value).unwrap(),
        )
        .await
        .unwrap();
    }
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers["test"];
    let mut saved = Session::new(home.path(), &selection, String::new());
    saved.messages.push(Message::user("start".into()));
    saved.messages.push(Message {
        text: "ok".into(),
        finished_at: Some(now()),
        ..Message::assistant()
    });
    saved.messages.push(Message::user("code".repeat(300_000)));
    let mut usage = ContextEstimate::new(&saved, &selection, provider).measurement();
    usage.prompt_tokens = 320_000;
    saved.messages.push(Message {
        text: "answer".into(),
        tokens: Some(320_000),
        context_usage: Some(usage),
        finished_at: Some(now()),
        ..Message::assistant()
    });
    let store = Store::new(home.path(), home.path());
    store.save(&saved).await.unwrap();
    let service = Service::new(home.path().into(), home.path().into()).unwrap();
    initialize(&service).await;
    service
        .call("session.resume", json!({"id":saved.id}))
        .await
        .unwrap();
    // A reload that re-levels thinking keeps the model and the projected input,
    // so the provider-measured sample must stay authoritative. The byte heuristic
    // would inflate this context past the threshold and compact it early.
    let mut models_file: Value = serde_json::from_slice(
        &tokio::fs::read(home.path().join(".config/sparrow/models.json"))
            .await
            .unwrap(),
    )
    .unwrap();
    models_file["providers"]["test"]["models"][0]["thinkingLevelMap"] =
        json!({"fast":"off","deep":"high"});
    tokio::fs::write(
        home.path().join(".config/sparrow/models.json"),
        serde_json::to_vec(&models_file).unwrap(),
    )
    .await
    .unwrap();
    service.call("agent.reload", json!({})).await.unwrap();
    assert_eq!(state(&service).await.thinking_level, "fast");
    service
        .call("agent.prompt", json!({"text":"continue"}))
        .await
        .unwrap();
    wait_idle(&service).await;
    let snapshot = state(&service).await;
    assert_eq!(
        snapshot.error, None,
        "the measured context has room; the turn must run"
    );
    assert!(
        snapshot
            .items
            .iter()
            .all(|item| item.status.as_deref() != Some("compacted")),
        "a thinking-only reload must never compact a measured context"
    );
    let requests = mock.requests.lock().await;
    assert_eq!(requests.len(), 1);
    assert!(requests[0]["max_tokens"].as_u64().unwrap() > 30_000);
    drop(requests);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn automatic_compaction_cuts_inside_a_long_tool_turn_instead_of_leaving_the_context_full() {
    let (home, service, _, server) = fixture("compaction", json!({"*":"allow"})).await;
    service.close().await.unwrap();
    let (config, models) = config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers["test"];
    let mut saved = Session::new(home.path(), &selection, String::new());
    saved.messages.push(Message::user("start".into()));
    saved.messages.push(Message {
        text: "ok".into(),
        finished_at: Some(now()),
        ..Message::assistant()
    });
    saved
        .messages
        .push(Message::user("run a long autonomous task".into()));
    // Only the first two messages predate the tool turn; everything after the last user
    // message is too large to fit the window together with a following request.
    for round in 0..20 {
        saved.messages.push(Message {
            calls: vec![ToolCall {
                id: format!("call-{round}"),
                name: "bash".into(),
                arguments: "{}".into(),
            }],
            finished_at: Some(now()),
            ..Message::assistant()
        });
        saved.messages.push(Message {
            role: "tool".into(),
            tool_call_id: format!("call-{round}"),
            text: "line of tool output ".repeat(200),
            finished_at: Some(now()),
            ..Message::default()
        });
    }
    let store = Store::new(home.path(), home.path());
    store.save(&saved).await.unwrap();
    let service = Service::new(home.path().into(), home.path().into()).unwrap();
    initialize(&service).await;
    service
        .call("session.resume", json!({"id":saved.id}))
        .await
        .unwrap();
    prompt_and_wait(&service, "continue").await;
    let snapshot = state(&service).await;
    assert!(
        snapshot
            .items
            .iter()
            .any(|i| i.status.as_deref() == Some("compacted"))
    );
    // The cut is inside the tool turn, not at the last user message far behind it.
    let saved = store.load(Some(&saved.id)).await.unwrap().unwrap();
    assert!(saved.first_kept > 2);
    assert_ne!(saved.messages[saved.first_kept].role, "tool");
    assert!(
        ContextEstimate::new(&saved, &selection, provider).tokens()
            < selection.model.context_window
    );
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn split_turn_compaction_merges_prefix_summary_and_tracks_files() {
    let (home, service, mock, server) = fixture("summary-budget-limit", json!({"*":"allow"})).await;
    service.close().await.unwrap();
    let (mut config, mut models) = config::load(home.path()).await.unwrap();
    // Match the failing session's DeepSeek dialect and foreground Max effort.
    models.providers.get_mut("test").unwrap().rig_provider = Some("deepseek".into());
    tokio::fs::write(
        home.path().join(".config/sparrow/models.json"),
        serde_json::to_vec(&models).unwrap(),
    )
    .await
    .unwrap();
    config.default_thinking_level = "max".into();
    config.compaction.keep_recent_tokens = 1;
    tokio::fs::write(
        home.path().join(".config/sparrow/config.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .await
    .unwrap();
    let selection = models.default_selection(&config).unwrap();
    let mut saved = Session::new(home.path(), &selection, String::new());
    saved.messages = vec![
        Message::user("inspect the project".into()),
        Message {
            calls: vec![ToolCall {
                id: "read-1".into(),
                name: "read".into(),
                arguments: r#"{"path":"a.txt"}"#.into(),
            }],
            finished_at: Some(now()),
            ..Message::assistant()
        },
        Message {
            role: "tool".into(),
            tool_call_id: "read-1".into(),
            text: "alpha".into(),
            finished_at: Some(now()),
            ..Message::default()
        },
        Message {
            calls: vec![ToolCall {
                id: "edit-1".into(),
                name: "edit".into(),
                arguments: r#"{"path":"a.txt","edits":[]}"#.into(),
            }],
            finished_at: Some(now()),
            ..Message::assistant()
        },
        Message {
            role: "tool".into(),
            tool_call_id: "edit-1".into(),
            text: "edited".into(),
            finished_at: Some(now()),
            ..Message::default()
        },
        Message::user("add a feature".into()),
        Message {
            calls: vec![ToolCall {
                id: "write-1".into(),
                name: "write".into(),
                arguments: r#"{"path":"b.txt","content":"b"}"#.into(),
            }],
            finished_at: Some(now()),
            ..Message::assistant()
        },
        Message {
            role: "tool".into(),
            tool_call_id: "write-1".into(),
            text: "written".into(),
            finished_at: Some(now()),
            ..Message::default()
        },
        Message {
            text: "done".into(),
            finished_at: Some(now()),
            ..Message::assistant()
        },
    ];
    let id = saved.id.clone();
    let store = Store::new(home.path(), home.path());
    store.save(&saved).await.unwrap();
    let service = Service::new(home.path().into(), home.path().into()).unwrap();
    initialize(&service).await;
    service
        .call("session.resume", json!({"id": id}))
        .await
        .unwrap();
    service.call("agent.compact", json!({})).await.unwrap();
    wait_idle(&service).await;
    let snapshot = state(&service).await;
    assert_eq!(snapshot.error, None);
    assert!(
        snapshot
            .items
            .iter()
            .any(|item| item.status.as_deref() == Some("compacted"))
    );
    let saved = store.load(Some(&id)).await.unwrap().unwrap();
    // The cut lands on the last assistant message and splits the second user span.
    assert_eq!(saved.first_kept, 8);
    assert_eq!(saved.thinking_level, "max");
    assert!(saved.summary.contains("Turn Context (split turn)"));
    assert!(
        saved
            .summary
            .ends_with("\n\n<modified-files>\na.txt\nb.txt\n</modified-files>")
    );
    assert!(!saved.summary.contains("<read-files>"));
    assert_eq!(
        saved.compaction_details,
        Some(crate::core::compaction::CompactionDetails {
            read_files: vec![],
            modified_files: vec!["a.txt".into(), "b.txt".into()],
        })
    );
    assert!(!saved.summary.contains("incomplete checkpoint"));
    let requests = mock.requests.lock().await;
    assert_eq!(requests.len(), 6);
    assert_eq!(
        requests
            .iter()
            .map(|r| r["max_tokens"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        vec![819, 1638, 3276, 512, 1024, 2048]
    );
    // History and split-turn summaries both retry without changing Max thinking.
    for request in requests.iter() {
        assert!(request.get("tools").is_none());
        assert_eq!(request["thinking"], json!({"type": "enabled"}));
        assert_eq!(request["reasoning_effort"], "max");
    }
    let history = requests[0]["messages"][1]["content"].as_str().unwrap();
    assert!(history.contains("[User]: inspect the project"));
    assert!(history.contains(r#"[Assistant tool calls]: read(path="a.txt")"#));
    assert!(history.contains("[Tool result]: alpha"));
    assert!(!history.contains("add a feature"));
    let prefix = requests[3]["messages"][1]["content"].as_str().unwrap();
    assert!(prefix.contains("# Instructions"));
    assert!(prefix.contains("[User]: add a feature"));
    assert!(prefix.contains("write("));
    assert!(prefix.contains(r#"path="b.txt""#));
    drop(requests);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn summary_output_retries_stop_at_remaining_context_and_preserve_the_checkpoint() {
    let (home, service, mock, server) = fixture("summary-length", json!({"*":"allow"})).await;
    service.close().await.unwrap();
    let (mut config, mut models) = config::load(home.path()).await.unwrap();
    config.compaction.keep_recent_tokens = 1;
    models.providers.get_mut("test").unwrap().models[0].context_window = 6000;
    for (file, value) in [
        ("config.json", serde_json::to_value(&config).unwrap()),
        ("models.json", serde_json::to_value(&models).unwrap()),
    ] {
        tokio::fs::write(
            home.path().join(".config/sparrow").join(file),
            serde_json::to_vec(&value).unwrap(),
        )
        .await
        .unwrap();
    }
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers["test"];
    let mut saved = Session::new(home.path(), &selection, String::new());
    saved.summary = "previous complete checkpoint".into();
    saved.messages = vec![
        Message::user("inspect the project".into()),
        Message {
            text: "done".into(),
            finished_at: Some(now()),
            ..Message::assistant()
        },
    ];
    let request = model::summarization_request(
        &selection,
        provider,
        crate::core::compaction::SUMMARY_SYSTEM_PROMPT,
        crate::core::compaction::turn_prefix_prompt(
            &crate::core::compaction::serialize_conversation(&saved.messages[..1]),
        ),
        crate::core::compaction::turn_prefix_max_tokens(
            config.compaction.reserve_tokens,
            selection.model.max_tokens,
        ),
    );
    let limit =
        ContextEstimate::new(&saved, &selection, provider).output_limit(&request, &selection);
    assert!(limit > 512 && limit < selection.model.max_tokens);
    let store = Store::new(home.path(), home.path());
    store.save(&saved).await.unwrap();
    let service = Service::new(home.path().into(), home.path().into()).unwrap();
    initialize(&service).await;
    service
        .call("session.resume", json!({"id": saved.id}))
        .await
        .unwrap();
    service.call("agent.compact", json!({})).await.unwrap();
    wait_idle(&service).await;
    assert!(
        state(&service)
            .await
            .error
            .unwrap()
            .contains("output token limit")
    );
    let after = store.load(Some(&saved.id)).await.unwrap().unwrap();
    assert_eq!(after.first_kept, saved.first_kept);
    assert_eq!(after.summary, saved.summary);
    assert_eq!(
        serde_json::to_value(&after.messages).unwrap(),
        serde_json::to_value(&saved.messages).unwrap()
    );
    let requests = mock.requests.lock().await;
    assert_eq!(requests[0]["max_tokens"], 512);
    assert_eq!(requests.last().unwrap()["max_tokens"], limit);
    assert!(
        requests
            .windows(2)
            .all(|pair| pair[1]["max_tokens"].as_u64().unwrap()
                > pair[0]["max_tokens"].as_u64().unwrap())
    );
    assert!(requests.len() <= 4);
    drop(requests);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn cancelling_an_output_budget_retry_preserves_the_checkpoint() {
    let (home, service, mock, server) = fixture("summary-budget-slow", json!({"*":"allow"})).await;
    allow_short_compaction(&service, home.path()).await;
    let (config, models) = config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let mut saved = Session::new(home.path(), &selection, String::new());
    saved.summary = "previous complete checkpoint".into();
    saved.messages = vec![
        Message::user("inspect the project".into()),
        Message {
            text: "done".into(),
            finished_at: Some(now()),
            ..Message::assistant()
        },
    ];
    let store = Store::new(home.path(), home.path());
    store.save(&saved).await.unwrap();
    service
        .call("session.resume", json!({"id": saved.id}))
        .await
        .unwrap();
    service.call("agent.compact", json!({})).await.unwrap();
    wait_requests(&mock, 3).await;
    service.call("agent.cancel", json!({})).await.unwrap();
    wait_idle(&service).await;
    assert!(
        state(&service)
            .await
            .items
            .iter()
            .any(|item| item.text == "Context compaction cancelled")
    );
    let after = store.load(Some(&saved.id)).await.unwrap().unwrap();
    assert_eq!(after.first_kept, saved.first_kept);
    assert_eq!(after.summary, saved.summary);
    assert_eq!(
        serde_json::to_value(&after.messages).unwrap(),
        serde_json::to_value(&saved.messages).unwrap()
    );
    assert_eq!(mock.count.load(std::sync::atomic::Ordering::Relaxed), 3);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn repeated_compaction_updates_the_previous_summary_and_carries_file_lists() {
    let (home, service, mock, server) = fixture("compaction", json!({"*":"allow"})).await;
    service.close().await.unwrap();
    let (mut config, models) = config::load(home.path()).await.unwrap();
    config.compaction.keep_recent_tokens = 1;
    tokio::fs::write(
        home.path().join(".config/sparrow/config.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .await
    .unwrap();
    let selection = models.default_selection(&config).unwrap();
    let mut saved = Session::new(home.path(), &selection, String::new());
    saved.summary = "old checkpoint".into();
    saved.compaction_details = Some(crate::core::compaction::CompactionDetails {
        read_files: vec![],
        modified_files: vec!["old.txt".into()],
    });
    saved.messages = vec![
        Message::user("first".into()),
        Message {
            calls: vec![ToolCall {
                id: "edit-1".into(),
                name: "edit".into(),
                arguments: r#"{"path":"old-history.txt","edits":[]}"#.into(),
            }],
            finished_at: Some(now()),
            ..Message::assistant()
        },
        Message {
            role: "tool".into(),
            tool_call_id: "edit-1".into(),
            text: "edited".into(),
            finished_at: Some(now()),
            ..Message::default()
        },
        Message {
            text: "ok".into(),
            finished_at: Some(now()),
            ..Message::assistant()
        },
        Message::user("next".into()),
        Message {
            text: "done".into(),
            finished_at: Some(now()),
            ..Message::assistant()
        },
    ];
    let id = saved.id.clone();
    let store = Store::new(home.path(), home.path());
    store.save(&saved).await.unwrap();
    let service = Service::new(home.path().into(), home.path().into()).unwrap();
    initialize(&service).await;
    service
        .call("session.resume", json!({"id": id}))
        .await
        .unwrap();
    service.call("agent.compact", json!({})).await.unwrap();
    wait_idle(&service).await;
    assert_eq!(state(&service).await.error, None);
    let saved = store.load(Some(&id)).await.unwrap().unwrap();
    assert_eq!(saved.first_kept, 5);
    assert_eq!(
        saved.compaction_details,
        Some(crate::core::compaction::CompactionDetails {
            read_files: vec![],
            modified_files: vec!["old-history.txt".into(), "old.txt".into()],
        })
    );
    let requests = mock.requests.lock().await;
    let history = requests[0]["messages"][1]["content"].as_str().unwrap();
    assert!(history.contains("<previous-summary>\nold checkpoint\n</previous-summary>"));
    assert!(history.contains("Update the existing structured summary with new information"));
    assert!(history.contains("[User]: first"));
    let prefix = requests[1]["messages"][1]["content"].as_str().unwrap();
    assert!(prefix.contains("[User]: next"));
    drop(requests);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn automatic_compaction_skips_when_the_keep_budget_covers_the_whole_context() {
    let (home, service, mock, server) = fixture("compaction", json!({"*":"allow"})).await;
    service.close().await.unwrap();
    let (mut config, models) = config::load(home.path()).await.unwrap();
    // The keep budget covers everything, so pi has no cut point: automatic
    // compaction must skip instead of failing the turn.
    config.compaction.keep_recent_tokens = 1_000_000;
    tokio::fs::write(
        home.path().join(".config/sparrow/config.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .await
    .unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers["test"];
    let mut saved = Session::new(home.path(), &selection, String::new());
    saved.messages.push(Message::user("x".repeat(16_000)));
    let mut usage = ContextEstimate::new(&saved, &selection, provider).measurement();
    usage.prompt_tokens = 11_000;
    saved.messages.push(Message {
        text: "ok".into(),
        tokens: Some(11_000),
        context_usage: Some(usage),
        finished_at: Some(now()),
        ..Message::assistant()
    });
    let store = Store::new(home.path(), home.path());
    store.save(&saved).await.unwrap();
    let service = Service::new(home.path().into(), home.path().into()).unwrap();
    initialize(&service).await;
    service
        .call("session.resume", json!({"id":saved.id}))
        .await
        .unwrap();
    prompt_and_wait(&service, "continue").await;
    let snapshot = state(&service).await;
    assert!(
        snapshot
            .items
            .iter()
            .all(|item| item.status.as_deref() != Some("compacted"))
    );
    assert_eq!(mock.count.load(std::sync::atomic::Ordering::Relaxed), 1);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn manual_compaction_fails_when_the_keep_budget_covers_the_whole_context() {
    let (home, service, mock, server) = fixture("normal", json!({"*":"allow"})).await;
    prompt_and_wait(&service, "first").await;
    service.call("agent.compact", json!({})).await.unwrap();
    wait_idle(&service).await;
    let snapshot = state(&service).await;
    assert!(
        snapshot
            .error
            .as_deref()
            .unwrap()
            .contains("No conversation to compact")
    );
    let saved = Store::new(home.path(), home.path())
        .load(None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.first_kept, 0);
    assert!(saved.summary.is_empty());
    assert_eq!(mock.count.load(std::sync::atomic::Ordering::Relaxed), 1);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}
