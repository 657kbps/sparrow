use super::*;
use crate::core::{
    compaction, config,
    model::{self, ContextEstimate},
    session::{Message, Session, Store, ToolCall, now},
};

#[tokio::test]
async fn automatic_compaction_and_output_budget_use_measured_input_after_resume() {
    for (total_tokens, should_compact) in [(313_966, false), (367_700, true)] {
        let (home, service, mock, server) = fixture("normal", json!({"*":"allow"})).await;
        service.close().await.unwrap();
        let (mut config, mut models) = config::load(home.path()).await.unwrap();
        config.compaction.keep_recent_tokens = 20_000;
        let model = &mut models.providers.get_mut("test").unwrap().models[0];
        model.context_window = 384_000;
        model.effective_context_window_percent = 100;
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
        // A cut point is needed before the oversized prompt: a kept suffix that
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
async fn automatic_compaction_uses_server_total_plus_only_unmeasured_tool_output() {
    for (tool_bytes, should_compact) in [(28, false), (720_000, true)] {
        let (home, service, mock, server) =
            fixture("summary-respects-budget", json!({"*":"allow"})).await;
        service.close().await.unwrap();
        let (mut config, mut models) = config::load(home.path()).await.unwrap();
        config.compaction.keep_recent_tokens = 1000;
        let model = &mut models.providers.get_mut("test").unwrap().models[0];
        model.context_window = 272_000;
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
        saved.messages.push(Message::user("x".repeat(728_000)));
        let mut usage = ContextEstimate::new(&saved, &selection, provider).measurement();
        usage.prompt_tokens = 74_591;
        assert!(usage.input_bytes > usage.prompt_tokens * 8);
        saved.messages.push(Message {
            tokens: Some(77_115),
            calls: vec![ToolCall {
                id: "call".into(),
                name: "bash".into(),
                arguments: "{}".into(),
            }],
            context_usage: Some(usage),
            finished_at: Some(now()),
            ..Message::assistant()
        });
        saved.messages.push(Message {
            role: "tool".into(),
            tool_call_id: "call".into(),
            text: "x".repeat(tool_bytes),
            finished_at: Some(now()),
            ..Message::default()
        });
        let estimate = ContextEstimate::new(&saved, &selection, provider);
        assert_eq!(estimate.tokens(), 77_115 + (tool_bytes as u64).div_ceil(4));
        if should_compact {
            let request = model::compaction_request(&saved, &selection, provider, 819);
            // Bounded tool output and no replayed agent system prompt leave
            // ample output capacity, even when the foreground context is full.
            assert_eq!(
                estimate.output_limit(&request, &selection),
                selection.model.max_tokens
            );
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
        assert_eq!(snapshot.error, None, "tool bytes: {tool_bytes}");
        assert_eq!(
            snapshot
                .items
                .iter()
                .any(|item| item.status.as_deref() == Some("compacted")),
            should_compact,
            "tool bytes: {tool_bytes}"
        );
        let requests = mock.requests.lock().await;
        assert_eq!(requests.len(), if should_compact { 2 } else { 1 });
        if should_compact {
            assert!(requests[0]["max_tokens"].as_u64().unwrap() >= 10);
            // Only temporary summary input is reduced; the retained transcript is intact.
            let persisted = store.load(Some(&saved.id)).await.unwrap().unwrap();
            assert_eq!(persisted.messages[2].text, saved.messages[2].text);
            assert_eq!(persisted.messages[4].text, saved.messages[4].text);
        }
        drop(requests);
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
        json!({"off":"fast","high":"deep"});
    tokio::fs::write(
        home.path().join(".config/sparrow/models.json"),
        serde_json::to_vec(&models_file).unwrap(),
    )
    .await
    .unwrap();
    service.call("agent.reload", json!({})).await.unwrap();
    assert_eq!(state(&service).await.thinking_level, "off");
    assert_eq!(state(&service).await.thinking_label, "fast");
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
    assert!(requests[0]["max_tokens"].as_u64().unwrap() > 20_000);
    drop(requests);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn automatic_compaction_keeps_the_new_user_turn_raw_and_summarizes_the_long_tool_turn() {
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
    // The new user turn stays raw; the older tool-heavy turn is summarized.
    let saved = store.load(Some(&saved.id)).await.unwrap().unwrap();
    assert!(saved.first_kept > 2);
    assert_eq!(saved.messages[saved.first_kept].text, "continue");
    assert!(
        ContextEstimate::new(&saved, &selection, provider).tokens()
            < selection.model.context_window
    );
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn manual_compaction_keeps_recent_raw_turns_and_summarizes_older_history() {
    let (home, service, mock, server) = fixture("normal", json!({"*":"allow"})).await;
    let (mut config, models) = config::load(home.path()).await.unwrap();
    config.compaction.keep_recent_tokens = 5;
    tokio::fs::write(
        home.path().join(".config/sparrow/config.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .await
    .unwrap();
    service.call("agent.reload", json!({})).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let mut saved = Session::new(home.path(), &selection, String::new());
    saved.messages = vec![
        Message::user("first task".into()),
        Message {
            text: "ok".into(),
            finished_at: Some(now()),
            ..Message::assistant()
        },
        Message::user("second task".into()),
        Message {
            text: "ok".into(),
            finished_at: Some(now()),
            ..Message::assistant()
        },
        Message::user("third task".into()),
        Message {
            text: "ok".into(),
            finished_at: Some(now()),
            ..Message::assistant()
        },
    ]
    .into();
    let id = saved.id.clone();
    let store = Store::new(home.path(), home.path());
    store.save(&saved).await.unwrap();
    service
        .call("session.resume", json!({"id": id}))
        .await
        .unwrap();
    service.call("agent.compact", json!({})).await.unwrap();
    wait_idle(&service).await;
    assert_eq!(state(&service).await.error, None);
    let saved = store.load(Some(&id)).await.unwrap().unwrap();
    assert_eq!(saved.first_kept, 4);
    assert_eq!(saved.messages[saved.first_kept].text, "third task");
    assert_eq!(saved.active_checkpoint().unwrap().replacement.len(), 1);
    assert_eq!(
        saved.active_checkpoint().unwrap().covers_through_message_id,
        saved.messages[3].id
    );
    let requests = mock.requests.lock().await;
    let summary = requests[0].to_string();
    assert!(summary.contains("first task"));
    assert!(summary.contains("second task"));
    assert!(!summary.contains("third task"));
    drop(requests);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn local_compaction_uses_standalone_transcript_without_changing_thinking() {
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
    config.default_model = "test/model/max".into();
    config.compaction.summary_max_tokens = 819;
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
    ]
    .into();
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
    assert_eq!(saved.first_kept, saved.messages.len());
    assert_eq!(saved.thinking_level, "max");
    assert!(saved.summary.is_empty());
    let replacement = &saved.active_checkpoint().unwrap().replacement;
    assert_eq!(replacement.len(), 1);
    assert!(replacement[0].text.starts_with(compaction::SUMMARY_PREFIX));
    assert!(!replacement[0].text.contains("incomplete checkpoint"));
    let requests = mock.requests.lock().await;
    assert_eq!(requests.len(), 3);
    assert_eq!(
        requests
            .iter()
            .map(|r| r["max_tokens"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        vec![819, 1638, 3276]
    );
    // One handoff request retries without changing Max thinking.
    for request in requests.iter() {
        assert!(request.get("tools").is_none());
        assert_eq!(request["thinking"], json!({"type": "enabled"}));
        assert_eq!(request["reasoning_effort"], "max");
    }
    let messages = requests[0]["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert!(message_text(&messages[0]["content"]).contains("context summarization assistant"));
    let transcript = message_text(&messages[1]["content"]);
    assert!(transcript.contains("inspect the project"));
    assert!(transcript.contains("[Tool call read-1] read"));
    assert!(transcript.contains("[Tool result read-1"));
    assert!(transcript.contains("alpha"));
    assert!(
        messages
            .iter()
            .any(|message| message_text(&message["content"]).contains("add a feature"))
    );
    assert!(
        message_text(&messages.last().unwrap()["content"])
            .contains("CONTEXT CHECKPOINT COMPACTION")
    );
    drop(requests);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn provider_input_recovery_folds_the_prefix_instead_of_discarding_it() {
    let (home, service, mock, server) =
        fixture("summary-context-limit", json!({"*":"allow"})).await;
    let (config, models) = config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    let mut session = Session::new(home.path(), &selection, String::new());
    session.messages = vec![
        Message::user("old task".into()),
        Message {
            text: "old progress".into(),
            ..Message::assistant()
        },
        Message::user("current task".into()),
    ]
    .into();
    let request = model::compaction_request(&session, &selection, provider, 819);
    let summary = model::summarize(
        &reqwest::Client::new(),
        provider,
        request,
        selection.model.max_tokens,
        |_| 4096,
        config.agent.timeouts(),
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(summary, "summary");
    let requests = mock.requests.lock().await;
    assert_eq!(requests.len(), 3); // Rejected full input, complete prefix, then merged suffix.
    assert!(requests.iter().all(|request| request["max_tokens"] == 819));
    assert!(requests[1].to_string().contains("old task"));
    assert!(requests[1].to_string().contains("old progress"));
    assert!(requests[2].to_string().contains("current task"));
    assert!(requests[2].to_string().contains("<previous-summary>"));
    assert_eq!(session.messages.len(), 3);
    drop(requests);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn context_limited_summary_reserves_output_and_folds_every_entry_in_order() {
    for ceiling in [300, 2289] {
        let (home, service, mock, server) = fixture("summary-fold", json!({"*":"allow"})).await;
        let (config, models) = config::load(home.path()).await.unwrap();
        let mut selection = models.default_selection(&config).unwrap();
        selection.thinking = "max".into();
        let provider = &models.providers[&selection.provider];
        let mut session = Session::new(home.path(), &selection, String::new());
        session.messages = vec![
            Message::user("EARLY_REQUIREMENT".into()),
            Message::user("MIDDLE_DECISION".into()),
            Message::user("CURRENT_TASK".into()),
        ]
        .into();
        let original = serde_json::to_value(&session.messages).unwrap();
        let request = model::compaction_request(&session, &selection, provider, 8192);
        let summary = model::summarize(
            &reqwest::Client::new(),
            provider,
            request,
            4096,
            |request| {
                if format!("{:?}", request.inputs).matches("[User]").count() > 1 {
                    ceiling
                } else {
                    8192
                }
            },
            config.agent.timeouts(),
            &tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(summary, "EARLY_REQUIREMENT MIDDLE_DECISION CURRENT_TASK");
        assert_eq!(serde_json::to_value(&session.messages).unwrap(), original);
        let requests = mock.requests.lock().await;
        if ceiling == 300 {
            assert_eq!(requests.len(), 3);
            assert!(requests.iter().all(|request| request["max_tokens"] == 4096));
            assert!(!requests[0].to_string().contains("CURRENT_TASK"));
            assert!(requests[1].to_string().contains("<previous-summary>"));
            assert!(requests[2].to_string().contains("CURRENT_TASK"));
        } else {
            // Even the empty request only advertises 4096 output tokens here.
            // A feasible reservation lets this complete history use its 2289
            // available tokens instead of demanding an impossible 4096 reserve.
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0]["max_tokens"], ceiling);
            assert!(requests[0].to_string().contains("CURRENT_TASK"));
        }
        assert!(requests.iter().all(|request| {
            request["reasoning_effort"] == "max" && request.get("tools").is_none()
        }));
        drop(requests);
        service.close().await.unwrap();
        server.abort();
        let _ = server.await;
    }
}

#[tokio::test]
async fn spark_maximum_summary_target_does_not_fragment_short_history() {
    let (home, service, mock, server) = fixture("normal", json!({"*":"allow"})).await;
    let (mut config, models) = config::load(home.path()).await.unwrap();
    config.compaction.summary_max_tokens = 128_000;
    let mut selection = models.default_selection(&config).unwrap();
    selection.model = models
        .find("openai-codex", "gpt-5.3-codex-spark")
        .unwrap()
        .clone();
    assert_eq!(selection.model.context_window, 128_000);
    assert_eq!(selection.model.max_tokens, 128_000);
    let provider = &models.providers[&selection.provider];
    let mut session = Session::new(home.path(), &selection, String::new());
    session.messages = (0..65)
        .map(|i| Message::user(format!("requirement {i}")))
        .collect();
    let original = serde_json::to_value(&session.messages).unwrap();
    let request = model::compaction_request(
        &session,
        &selection,
        provider,
        config.compaction.summary_max_tokens,
    );
    let estimate = ContextEstimate::new(&session, &selection, provider);
    let full_capacity = estimate.output_limit(&request, &selection);
    assert!(full_capacity > 110_000 && full_capacity < config.compaction.summary_max_tokens);
    let summary = model::summarize(
        &reqwest::Client::new(),
        provider,
        request,
        selection.model.max_tokens,
        |request| estimate.output_limit(request, &selection),
        config.agent.timeouts(),
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(summary, "summary");
    let requests = mock.requests.lock().await;
    assert_eq!(
        requests.len(),
        1,
        "short history should fit in one summary request"
    );
    let max_tokens = requests[0]
        .get("max_completion_tokens")
        .or_else(|| requests[0].get("max_tokens"))
        .and_then(serde_json::Value::as_u64)
        .unwrap();
    assert!(max_tokens > 0 && max_tokens <= full_capacity);
    for i in 0..65 {
        assert!(
            requests[0]
                .to_string()
                .contains(&format!("requirement {i}"))
        );
    }
    assert_eq!(serde_json::to_value(&session.messages).unwrap(), original);
    drop(requests);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn a_successful_lower_output_budget_is_reused_by_later_batches() {
    let (home, service, mock, server) = fixture("normal", json!({"*":"allow"})).await;
    let (config, models) = config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    let mut session = Session::new(home.path(), &selection, String::new());
    session.messages = (0..65)
        .map(|i| Message::user(format!("requirement {i}")))
        .collect();
    let request = model::compaction_request(&session, &selection, provider, 4096);
    let summary = model::summarize(
        &reqwest::Client::new(),
        provider,
        request,
        4096,
        |request| {
            if format!("{:?}", request.inputs).contains("[User]") {
                300
            } else {
                4096
            }
        },
        config.agent.timeouts(),
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(summary, "summary");
    let requests = mock.requests.lock().await;
    assert_eq!(
        requests.len(),
        2,
        "don't fragment again after the lower budget succeeds"
    );
    assert!(requests.iter().all(|request| request["max_tokens"] == 300));
    assert!(requests[1].to_string().contains("<previous-summary>"));
    assert!(requests[1].to_string().contains("requirement 64"));
    drop(requests);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn rolling_summaries_have_a_bounded_provider_call_budget() {
    let (home, service, mock, server) = fixture("normal", json!({"*":"allow"})).await;
    let (config, models) = config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    let mut session = Session::new(home.path(), &selection, String::new());
    session.messages = (0..66)
        .map(|i| Message::user(format!("task {i}")))
        .collect();
    let original = serde_json::to_value(&session.messages).unwrap();
    let request = model::compaction_request(&session, &selection, provider, 4096);
    let error = model::summarize(
        &reqwest::Client::new(),
        provider,
        request,
        4096,
        |request| {
            if format!("{:?}", request.inputs).matches("[User]").count() > 1 {
                0
            } else {
                4096
            }
        },
        config.agent.timeouts(),
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("64-call summary limit"));
    assert_eq!(mock.requests.lock().await.len(), 64);
    assert_eq!(serde_json::to_value(&session.messages).unwrap(), original);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn a_failed_late_fold_never_commits_a_partial_checkpoint() {
    let (home, service, mock, server) =
        fixture("summary-fold-fail-last", json!({"*":"allow"})).await;
    service.close().await.unwrap();
    let (mut config, mut models) = config::load(home.path()).await.unwrap();
    config.compaction.summary_max_tokens = 1024;
    config.compaction.keep_recent_tokens = 0;
    models.providers.get_mut("test").unwrap().models[0].context_window = 7500;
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
    let mut saved = Session::new(home.path(), &selection, String::new());
    saved.summary = "previous complete checkpoint".into();
    saved.messages = vec![
        Message::user(format!(
            "EARLY_REQUIREMENT {}",
            "first evidence ".repeat(1000)
        )),
        Message::user(format!(
            "MIDDLE_DECISION {}",
            "middle evidence ".repeat(1000)
        )),
        Message::user("CURRENT_TASK".into()),
    ]
    .into();
    let original = serde_json::to_value(&saved.messages).unwrap();
    let store = Store::new(home.path(), home.path());
    store.save(&saved).await.unwrap();
    let service = Service::new(home.path().into(), home.path().into()).unwrap();
    initialize(&service).await;
    service
        .call("session.resume", json!({"id":saved.id}))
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
    assert_eq!(after.summary, saved.summary);
    assert_eq!(after.context_generation, saved.context_generation);
    assert!(after.active_checkpoint().is_none());
    assert_eq!(serde_json::to_value(&after.messages).unwrap(), original);
    let requests = mock.requests.lock().await;
    assert!(requests.len() >= 3);
    assert!(!requests[0].to_string().contains("CURRENT_TASK"));
    assert!(
        requests
            .iter()
            .any(|r| r.to_string().contains("<previous-summary>"))
    );
    assert!(
        requests
            .last()
            .unwrap()
            .to_string()
            .contains("CURRENT_TASK")
    );
    drop(requests);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn summary_at_model_output_cap_fails_without_discarding_input() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (home, service, mock, server) =
        fixture("summary-context-budget", json!({"*":"allow"})).await;
    let (config, models) = config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    let mut session = Session::new(home.path(), &selection, String::new());
    session.messages = vec![
        Message::user("old task".into()),
        Message::user("current task".into()),
    ]
    .into();
    let request = model::compaction_request(&session, &selection, provider, 8192);
    let evaluations = AtomicUsize::new(0);
    let error = model::summarize(
        &reqwest::Client::new(),
        provider,
        request,
        512,
        |_| {
            evaluations.fetch_add(1, Ordering::Relaxed);
            8192
        },
        config.agent.timeouts(),
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert!(error.is::<model::OutputTokenLimit>());
    assert!(error.to_string().contains("512-token output ceiling"));
    assert_eq!(evaluations.load(Ordering::Relaxed), 1);
    let requests = mock.requests.lock().await;
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["max_tokens"], 512);
    assert!(requests[0].to_string().contains("old task"));
    drop(requests);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn summary_partitioning_honors_cancellation_before_dispatch() {
    let (home, service, mock, server) =
        fixture("summary-context-budget", json!({"*":"allow"})).await;
    let (config, models) = config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    let mut session = Session::new(home.path(), &selection, String::new());
    session.messages = vec![
        Message::user("old task".into()),
        Message::user("older progress".into()),
        Message::user("current task".into()),
    ]
    .into();
    let request = model::compaction_request(&session, &selection, provider, 8192);
    let initial_count = request.inputs.len();
    let cancel = tokio_util::sync::CancellationToken::new();
    let error = model::summarize(
        &reqwest::Client::new(),
        provider,
        request,
        4096,
        |request| {
            if request.inputs.len() < initial_count {
                cancel.cancel();
            }
            300
        },
        config.agent.timeouts(),
        &cancel,
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("Compaction cancelled"));
    assert!(mock.requests.lock().await.is_empty());
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn zero_output_capacity_recovery_is_bounded_and_protects_the_current_task() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (home, service, mock, server) = fixture("normal", json!({"*":"allow"})).await;
    let (config, models) = config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    for (old_messages, expected_evaluations, expected_error) in [
        (
            12,
            10, // Each partition probes both the batch and the carry-only capacity.
            "smallest transcript fragment exceed the context window",
        ),
        (
            0,
            2,
            "smallest transcript fragment exceed the context window",
        ),
    ] {
        let mut session = Session::new(home.path(), &selection, String::new());
        session.messages = (0..old_messages)
            .map(|index| Message::user(format!("old task {index}")))
            .collect();
        session.messages.push(Message::user("current task".into()));
        let original = serde_json::to_value(&session.messages).unwrap();
        let request = model::compaction_request(&session, &selection, provider, 819);
        let evaluations = AtomicUsize::new(0);
        let error = model::summarize(
            &reqwest::Client::new(),
            provider,
            request,
            selection.model.max_tokens,
            |_| {
                evaluations.fetch_add(1, Ordering::Relaxed);
                0
            },
            config.agent.timeouts(),
            &tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains(expected_error), "{error:#}");
        assert_eq!(evaluations.load(Ordering::Relaxed), expected_evaluations);
        assert_eq!(serde_json::to_value(&session.messages).unwrap(), original);
        assert!(mock.requests.lock().await.is_empty());
    }
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn zero_output_capacity_recovery_honors_cancellation() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (home, service, mock, server) = fixture("normal", json!({"*":"allow"})).await;
    let (config, models) = config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    let mut session = Session::new(home.path(), &selection, String::new());
    session.messages = vec![
        Message::user("old task".into()),
        Message::user("older progress".into()),
        Message::user("current task".into()),
    ]
    .into();
    let request = model::compaction_request(&session, &selection, provider, 819);
    let cancel = tokio_util::sync::CancellationToken::new();
    let evaluations = AtomicUsize::new(0);
    let error = model::summarize(
        &reqwest::Client::new(),
        provider,
        request,
        selection.model.max_tokens,
        |_| {
            if evaluations.fetch_add(1, Ordering::Relaxed) == 1 {
                cancel.cancel();
            }
            0
        },
        config.agent.timeouts(),
        &cancel,
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("Compaction cancelled"));
    assert_eq!(evaluations.load(Ordering::Relaxed), 2);
    assert!(mock.requests.lock().await.is_empty());
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn capacity_recovery_preserves_the_provider_input_retry_limit() {
    let (home, service, mock, server) =
        fixture("summary-context-limit-always", json!({"*":"allow"})).await;
    let (config, models) = config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    let mut session = Session::new(home.path(), &selection, String::new());
    session.messages = vec![
        Message::user("old task ".repeat(16384)),
        Message::user("current task".into()),
    ]
    .into();
    let request = model::compaction_request(&session, &selection, provider, 819);
    let error = model::summarize(
        &reqwest::Client::new(),
        provider,
        request,
        selection.model.max_tokens,
        |_| 4096,
        config.agent.timeouts(),
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert!(error.is::<model::InputContextLimit>());
    let requests = mock.requests.lock().await;
    assert_eq!(requests.len(), 9); // Initial request plus eight provider retries.
    assert!(requests.iter().all(|request| request["max_tokens"] == 819));
    // The unsummarized suffix stays queued; it isn't dropped into an alleged checkpoint.
    assert!(requests[0].to_string().contains("current task"));
    assert!(requests[1].to_string().contains("old task"));
    drop(requests);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn incomplete_batch_summaries_preserve_the_authoritative_checkpoint() {
    let (home, service, mock, server) = fixture("summary-length", json!({"*":"allow"})).await;
    service.close().await.unwrap();
    let (mut config, mut models) = config::load(home.path()).await.unwrap();
    config.compaction.keep_recent_tokens = 1;
    config.compaction.summary_max_tokens = 512;
    // The standalone summary still respects the real remaining context capacity.
    models.providers.get_mut("test").unwrap().models[0].context_window = 7500;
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
    ]
    .into();
    let request = model::compaction_request(
        &saved,
        &selection,
        provider,
        config.compaction.summary_max_tokens,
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
    let final_budget = requests.last().unwrap()["max_tokens"].as_u64().unwrap();
    assert!(final_budget > limit);
    assert!(final_budget <= selection.model.max_tokens);
    assert!(requests[0].to_string().contains("inspect the project"));
    assert!(
        requests
            .windows(2)
            .all(|pair| pair[1]["max_tokens"].as_u64().unwrap()
                > pair[0]["max_tokens"].as_u64().unwrap())
    );
    assert!(requests.len() <= 8);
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
    ]
    .into();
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
async fn legacy_summary_participates_in_single_handoff_without_cumulative_file_lists() {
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
    ]
    .into();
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
    assert_eq!(saved.first_kept, saved.messages.len());
    assert!(saved.summary.is_empty());
    let requests = mock.requests.lock().await;
    assert_eq!(requests.len(), 1);
    let messages = requests[0]["messages"].as_array().unwrap();
    assert!(message_text(&messages[1]["content"]).contains("old checkpoint"));
    assert!(
        messages
            .iter()
            .any(|message| message_text(&message["content"]).contains("first"))
    );
    assert!(
        messages
            .iter()
            .any(|message| message_text(&message["content"]).contains("[User]\nnext"))
    );
    drop(requests);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn automatic_compaction_uses_recent_tail_budget() {
    let (home, service, mock, server) = fixture("compaction", json!({"*":"allow"})).await;
    service.close().await.unwrap();
    let (mut config, models) = config::load(home.path()).await.unwrap();
    // A large recent-tail budget must not suppress the effective-window trigger.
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
    // Stay at the effective-window trigger regardless of catalog changes.
    let measured = selection.model.effective_context_window();
    usage.prompt_tokens = measured;
    saved.messages.push(Message {
        text: "ok".into(),
        tokens: Some(measured),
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
            .any(|item| item.status.as_deref() == Some("compacted"))
    );
    assert_eq!(mock.count.load(std::sync::atomic::Ordering::Relaxed), 2);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn manual_compaction_retries_after_a_checkpoint_and_one_failed_user_request() {
    let (home, service, mock, server) =
        fixture("summary-error-after-checkpoint", json!({"*":"allow"})).await;
    prompt_and_wait(&service, "first task").await;
    service.call("agent.compact", json!({})).await.unwrap();
    wait_idle(&service).await;
    assert_eq!(state(&service).await.error, None);
    let (mut config, _) = config::load(home.path()).await.unwrap();
    config.compaction.auto_compact_token_limit = Some(1);
    tokio::fs::write(
        home.path().join(".config/sparrow/config.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .await
    .unwrap();
    service.call("agent.reload", json!({})).await.unwrap();
    // The automatic summary fails before an assistant message can be created.
    service
        .call("agent.prompt", json!({"text":"current task"}))
        .await
        .unwrap();
    wait_idle(&service).await;
    assert!(state(&service).await.error.is_some());
    let store = Store::new(home.path(), home.path());
    let failed = store.load(None).await.unwrap().unwrap();
    assert_eq!(failed.messages.len() - failed.first_kept, 1);
    assert_eq!(failed.checkpoints.len(), 1);
    let transcript = serde_json::to_value(&failed.messages).unwrap();

    service.call("agent.compact", json!({})).await.unwrap();
    wait_idle(&service).await;
    assert_eq!(state(&service).await.error, None);
    let recovered = store.load(Some(&failed.id)).await.unwrap().unwrap();
    assert_eq!(recovered.checkpoints.len(), 2);
    assert_eq!(recovered.first_kept, recovered.messages.len());
    assert_eq!(
        serde_json::to_value(&recovered.messages).unwrap(),
        transcript
    );
    // The checkpoint is summary-only; the transcript remains the authority.
    assert_eq!(recovered.active_checkpoint().unwrap().replacement.len(), 1);

    // A checkpoint itself is valid context even with no new transcript messages.
    service.call("agent.compact", json!({})).await.unwrap();
    wait_idle(&service).await;
    assert_eq!(state(&service).await.error, None);
    let repeated = store.load(Some(&failed.id)).await.unwrap().unwrap();
    assert_eq!(repeated.checkpoints.len(), 3);
    assert_eq!(
        serde_json::to_value(&repeated.messages).unwrap(),
        transcript
    );
    assert_eq!(mock.requests.lock().await.len(), 5);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn manual_compaction_succeeds_even_for_short_history() {
    let (home, service, mock, server) = fixture("normal", json!({"*":"allow"})).await;
    prompt_and_wait(&service, "first").await;
    service.call("agent.compact", json!({})).await.unwrap();
    wait_idle(&service).await;
    let snapshot = state(&service).await;
    assert_eq!(snapshot.error, None);
    let saved = Store::new(home.path(), home.path())
        .load(None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.first_kept, saved.messages.len());
    assert!(saved.summary.is_empty());
    assert_eq!(saved.checkpoints.len(), 1);
    assert_eq!(mock.count.load(std::sync::atomic::Ordering::Relaxed), 2);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn context_constrained_output_token_limit_compacts_and_retries_turn_automatically() {
    use axum::{Json, Router, routing::post};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let home = crate::core::test_support::configured_home();
    let (mut config, mut models) = config::load(home.path()).await.unwrap();
    config.compaction.keep_recent_tokens = 1_000;
    let model = &mut models.providers.get_mut("deepseek").unwrap().models[0];
    model.context_window = 384_000;
    model.effective_context_window_percent = 90;
    model.max_tokens = 384_000;

    let requests = Arc::new(tokio::sync::Mutex::new(Vec::<Value>::new()));
    let captured = requests.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    models.providers.get_mut("deepseek").unwrap().base_url = url;
    models.providers.get_mut("deepseek").unwrap().api_key = Some("test".into());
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

    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(body): Json<Value>| {
            let captured = captured.clone();
            let counter = counter.clone();
            async move {
                let index = counter.fetch_add(1, Ordering::Relaxed);
                let is_summary = body.get("tools").is_none();
                captured.lock().await.push(body);
                let payload = if index == 0 {
                    // First foreground attempt hits FinishReason::Length under the
                    // context-constrained output ceiling before emitting visible output.
                    json!({"choices":[{"index":0,"delta":{},"finish_reason":"length"}],
                        "usage":{"prompt_tokens":345543,"completion_tokens":38457,"total_tokens":384000}})
                } else if is_summary {
                    json!({"choices":[{"index":0,"delta":{"content":"compacted history summary"},"finish_reason":"stop"}],
                        "usage":{"prompt_tokens":100,"completion_tokens":20,"total_tokens":120}})
                } else {
                    json!({"choices":[{"index":0,"delta":{"content":"recovered answer"},"finish_reason":"stop"}],
                        "usage":{"prompt_tokens":200,"completion_tokens":10,"total_tokens":210}})
                };
                (
                    [("content-type", "text/event-stream")],
                    format!("data: {payload}\n\ndata: [DONE]\n\n"),
                )
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers["deepseek"];
    let mut saved = Session::new(home.path(), &selection, String::new());
    saved.messages.push(Message::user("initial task".into()));
    saved.messages.push(Message {
        text: "working".into(),
        finished_at: Some(now()),
        ..Message::assistant()
    });
    saved.messages.push(Message::user("x".repeat(40_000)));
    let mut usage = ContextEstimate::new(&saved, &selection, provider).measurement();
    usage.prompt_tokens = 345_158;
    saved.messages.push(Message {
        tokens: Some(345_433),
        calls: vec![ToolCall {
            id: "call-1".into(),
            name: "bash".into(),
            arguments: "{}".into(),
        }],
        context_usage: Some(usage),
        finished_at: Some(now()),
        ..Message::assistant()
    });
    saved.messages.push(Message {
        role: "tool".into(),
        tool_call_id: "call-1".into(),
        text: "x".repeat(400),
        finished_at: Some(now()),
        ..Message::default()
    });
    let store = Store::new(home.path(), home.path());
    store.save(&saved).await.unwrap();

    let service = Service::new(home.path().into(), home.path().into()).unwrap();
    initialize(&service).await;
    service
        .call("session.resume", json!({"id": saved.id}))
        .await
        .unwrap();
    prompt_and_wait(&service, "next").await;

    let snapshot = state(&service).await;
    assert_eq!(snapshot.error, None);
    assert!(
        snapshot
            .items
            .iter()
            .any(|item| item.status.as_deref() == Some("compacted"))
    );
    let requests = requests.lock().await;
    assert_eq!(requests.len(), 3);
    // Attempt 1 had the 10% physical headroom (~38,456 tokens), not 57 tokens.
    assert_eq!(requests[0]["max_tokens"], 384_000 - 345_534);
    // Attempt 2 compacted the history; Attempt 3 retried with a much larger output budget.
    assert!(requests[1].get("tools").is_none());
    assert!(requests[2]["max_tokens"].as_u64().unwrap() > 350_000);
    drop(requests);

    let after = store.load(Some(&saved.id)).await.unwrap().unwrap();
    assert_eq!(after.checkpoints.len(), 1);
    assert_eq!(after.messages.last().unwrap().text, "recovered answer");
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}
