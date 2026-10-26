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
        config.compaction.reserve_tokens = Some(16_384);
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
        config.compaction.reserve_tokens = Some(16_384);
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
            assert_eq!(estimate.output_limit(&request, &selection), 0);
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
    config.compaction.reserve_tokens = Some(16_384);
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
async fn local_compaction_summarizes_native_history_once_without_file_lists() {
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
    assert_eq!(saved.first_kept, saved.messages.len());
    assert_eq!(saved.thinking_level, "max");
    assert!(saved.summary.is_empty());
    assert!(saved.compaction_details.is_none());
    let replacement = &saved.active_checkpoint().unwrap().replacement;
    assert_eq!(replacement.len(), 3);
    assert_eq!(replacement[0].text, "inspect the project");
    assert_eq!(replacement[1].text, "add a feature");
    assert!(!replacement[2].text.contains("incomplete checkpoint"));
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
    assert_eq!(messages[1]["content"], "inspect the project");
    // Rig normalizes historical calls to role-preserving text when no executable
    // tool definitions are advertised. Sparrow still supplies native history.
    assert!(message_text(&messages[2]["content"]).contains("read"));
    assert!(message_text(&messages[3]["content"]).contains("alpha"));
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
async fn input_recovery_recalculates_output_capacity_after_trimming() {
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
    ];
    let request = model::compaction_request(&session, &selection, provider, 819);
    let initial_count = request.inputs.len();
    let summary = model::summarize(
        &reqwest::Client::new(),
        provider,
        request,
        |request| {
            if request.inputs.len() == initial_count {
                1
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
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["max_tokens"], 1);
    assert_eq!(requests[1]["max_tokens"], 819);
    assert!(requests[1].to_string().contains("current task"));
    assert_eq!(session.messages.len(), 3);
    drop(requests);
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
        (12, 13, "Cannot safely reduce compaction input"),
        (0, 1, "Cannot safely reduce compaction input"),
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
    ];
    let request = model::compaction_request(&session, &selection, provider, 819);
    let cancel = tokio_util::sync::CancellationToken::new();
    let evaluations = AtomicUsize::new(0);
    let error = model::summarize(
        &reqwest::Client::new(),
        provider,
        request,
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
    session.messages = (0..12)
        .map(|index| Message::user(format!("old task {index}")))
        .collect();
    session.messages.push(Message::user("current task".into()));
    let request = model::compaction_request(&session, &selection, provider, 819);
    let initial_count = request.inputs.len();
    let error = model::summarize(
        &reqwest::Client::new(),
        provider,
        request,
        |request| {
            if request.inputs.len() == initial_count {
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
    assert!(error.is::<model::InputContextLimit>());
    let requests = mock.requests.lock().await;
    assert_eq!(requests.len(), 9); // Initial request plus eight provider retries.
    assert!(requests.iter().all(|request| request["max_tokens"] == 819));
    assert!(requests.iter().all(|request| {
        request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message_text(&message["content"]).contains("current task"))
    }));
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
    config.compaction.summary_max_tokens = 512;
    // Leave room for the expanded delegation policy while keeping the summary
    // retry ceiling below max_tokens. Production token accounting stays unchanged.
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
    ];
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
    assert_eq!(saved.first_kept, saved.messages.len());
    assert!(saved.summary.is_empty());
    assert!(saved.compaction_details.is_none());
    let requests = mock.requests.lock().await;
    assert_eq!(requests.len(), 1);
    let messages = requests[0]["messages"].as_array().unwrap();
    assert!(message_text(&messages[1]["content"]).contains("old checkpoint"));
    assert!(
        messages
            .iter()
            .any(|message| message_text(&message["content"]).contains("first"))
    );
    assert!(messages.iter().any(|message| message["content"] == "next"));
    drop(requests);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn automatic_compaction_ignores_the_legacy_all_role_retention_budget() {
    let (home, service, mock, server) = fixture("compaction", json!({"*":"allow"})).await;
    service.close().await.unwrap();
    let (mut config, models) = config::load(home.path()).await.unwrap();
    // The deprecated all-role budget must not suppress the new policy.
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
    // Stay at the effective-window trigger regardless of reserve/catalog changes.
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
    assert!(
        recovered
            .active_checkpoint()
            .unwrap()
            .replacement
            .iter()
            .any(|message| { message.role == "user" && message.text == "current task" })
    );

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
