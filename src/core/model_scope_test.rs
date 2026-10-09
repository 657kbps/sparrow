use super::*;
use serde_json::{Value, json};
fn models() -> Models {
    serde_json::from_value(json!({"providers":{
        "a":{"api":"openai-completions","baseUrl":"http://localhost:1","models":[
            {"id":"gpt-5","name":"GPT Five","reasoning":true,"contextWindow":100000,"maxTokens":4096},
            {"id":"gpt-5-fast","name":"Fast model","reasoning":true,"contextWindow":100000,"maxTokens":4096},
            {"id":"tag:exact","name":"Tagged model","reasoning":true,"contextWindow":100000,"maxTokens":4096},
            {"id":"literal[ab]","name":"Brackets","reasoning":false,"contextWindow":100000,"maxTokens":4096},
            {"id":"dated-20250101","name":"Dated model","reasoning":false,"contextWindow":100000,"maxTokens":4096},
            {"id":"dated-20260101","name":"Dated model","reasoning":false,"contextWindow":100000,"maxTokens":4096},
            {"id":"dated-latest","name":"Dated model","reasoning":false,"contextWindow":100000,"maxTokens":4096}]},
        "b":{"api":"openai-completions","baseUrl":"http://localhost:2","models":[
            {"id":"gpt-5","name":"Other GPT Five","reasoning":true,"contextWindow":100000,"maxTokens":4096},
            {"id":"namespace/item","name":"Nested ID","reasoning":false,"contextWindow":100000,"maxTokens":4096}]}
    }})).unwrap()
}
fn cfg(patterns: &[&str]) -> Config {
    Config {
        default_provider: "a".into(),
        default_model: "gpt-5".into(),
        enabled_models: patterns.iter().map(|pattern| pattern.to_string()).collect(),
        ..Config::default()
    }
}
fn references(selections: &[Selection]) -> Vec<String> {
    selections
        .iter()
        .map(|selection| {
            format!(
                "{}/{}:{}",
                selection.provider, selection.model.id, selection.thinking
            )
        })
        .collect()
}
#[test]
fn ordered_patterns_globs_case_insensitive_matching_and_first_override_win() {
    let models = models();
    let scope = resolve(
        &models,
        &cfg(&["B/GPT-5:high", "a/gpt-?:low", "gpt-*:medium"]),
    )
    .unwrap();
    assert_eq!(
        references(&scope),
        ["b/gpt-5:high", "a/gpt-5:low", "a/gpt-5-fast:medium"]
    );
    assert_eq!(
        references(&resolve(&models, &cfg(&["a/gpt-[45]:xhigh"])).unwrap()),
        ["a/gpt-5:xhigh"]
    );
    assert_eq!(
        references(&resolve(&models, &cfg(&["literal[ab]"])).unwrap()),
        ["a/literal[ab]:off"]
    );
    assert_eq!(
        references(&resolve(&models, &cfg(&["b/*"])).unwrap()),
        ["b/gpt-5:off"]
    );
    assert_eq!(
        references(&resolve(&models, &cfg(&["b/**"])).unwrap()),
        ["b/gpt-5:off", "b/namespace/item:off"]
    );
}
#[test]
fn exact_ids_with_colons_win_and_thinking_suffixes_follow_pi() {
    let models = models();
    for (pattern, expected) in [
        ("a/tag:exact", "a/tag:exact:off"),
        ("a/tag:exact:high", "a/tag:exact:high"),
        ("a/gpt-5:invalid:high", "a/gpt-5:off"),
        ("a/gpt-5:low:high", "a/gpt-5:low"),
        ("a/gpt-5:invalid", "a/gpt-5:off"),
    ] {
        assert_eq!(
            references(&resolve(&models, &cfg(&[pattern])).unwrap()),
            [expected]
        );
    }
}
#[test]
fn partial_names_prefer_aliases_then_latest_dated_version_and_no_matches_are_nonfatal() {
    let mut models = models();
    assert_eq!(
        references(&resolve(&models, &cfg(&["dated"])).unwrap()),
        ["a/dated-latest:off"]
    );
    models
        .providers
        .get_mut("a")
        .unwrap()
        .models
        .retain(|model| model.id != "dated-latest");
    assert_eq!(
        references(&resolve(&models, &cfg(&["dated"])).unwrap()),
        ["a/dated-20260101:off"]
    );
    assert_eq!(
        references(&resolve(&models, &cfg(&["Fast model"])).unwrap()),
        ["a/gpt-5-fast:off"]
    );
    for patterns in [vec![], vec!["unknown-model"], vec![" "]] {
        assert!(resolve(&models, &cfg(&patterns)).unwrap().is_empty());
    }
    assert_eq!(
        resolve(&models, &cfg(&["unknown-model", "a/gpt-5"]))
            .unwrap()
            .len(),
        1
    );
    assert!(resolve(&models, &cfg(&["a/[broken*"])).is_err());
}
#[test]
fn startup_uses_scope_order_and_saved_default_but_reload_keeps_live_selection() {
    let models = models();
    let mut config = cfg(&["a/gpt-5-fast:high", "b/gpt-5:medium"]);
    assert_eq!(
        models.default_selection(&config).unwrap().model.id,
        "gpt-5-fast"
    );
    assert_eq!(models.default_selection(&config).unwrap().thinking, "high");
    config.default_provider = "b".into();
    assert_eq!(models.default_selection(&config).unwrap().provider, "b");
    assert_eq!(
        models.default_selection(&config).unwrap().thinking,
        "medium"
    );
    let current = models.select(&config, "a", "gpt-5", Some("low")).unwrap();
    assert_eq!(
        references(&[models.fallback_selection(&config, Some(&current)).unwrap()]),
        ["a/gpt-5:low"]
    );
    // A scope is not a catalog deletion: auxiliary models outside it still work.
    config.auxiliary_model = Some("a/gpt-5/low".into());
    assert_eq!(
        models
            .auxiliary_selection(&config)
            .unwrap()
            .unwrap()
            .model
            .id,
        "gpt-5"
    );
}
#[tokio::test]
async fn service_cycles_only_scoped_models_in_order_and_reload_keeps_live_selection() {
    use crate::core::Service;
    let home = tempfile::tempdir().unwrap();
    super::super::config::load(home.path()).await.unwrap();
    let directory = home.path().join(".config/sparrow");
    let mut config = cfg(&["b/gpt-5:high", "a/gpt-5-fast:medium"]);
    tokio::fs::write(
        directory.join("config.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .await
    .unwrap();
    tokio::fs::write(
        directory.join("models.json"),
        serde_json::to_vec(&models()).unwrap(),
    )
    .await
    .unwrap();
    let service = Service::new(home.path().into(), home.path().into()).unwrap();
    service.call("agent.initialize", json!({})).await.unwrap();
    assert_eq!(service.state().await.unwrap().model_name, "Other GPT Five");
    assert_eq!(service.state().await.unwrap().thinking_level, "high");
    service.call("model.cycle", json!({})).await.unwrap();
    assert_eq!(service.state().await.unwrap().model_name, "Fast model");
    assert_eq!(service.state().await.unwrap().thinking_level, "medium");
    service.call("model.cycle", json!({})).await.unwrap();
    assert_eq!(service.state().await.unwrap().model_name, "Other GPT Five");
    config.enabled_models = vec!["a/gpt-5:low".into()];
    tokio::fs::write(
        directory.join("config.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .await
    .unwrap();
    service.call("agent.reload", json!({})).await.unwrap();
    assert_eq!(
        service.state().await.unwrap().model_name,
        "Other GPT Five",
        "scope does not delete the current model"
    );
    service.call("model.cycle", json!({})).await.unwrap();
    assert_eq!(service.state().await.unwrap().model_name, "GPT Five");
    assert_eq!(service.state().await.unwrap().thinking_level, "low");
    service.close().await.unwrap();
}
#[tokio::test]
async fn service_exposes_the_last_usable_cache_rate_and_restores_it_from_session_snapshots() {
    use crate::core::Service;
    use axum::{Router, routing::post};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let count = Arc::new(AtomicUsize::new(0));
    let router = Router::new().route(
        "/chat/completions",
        post(move || {
            let count = count.clone();
            async move {
                let request = count.fetch_add(1, Ordering::SeqCst);
                let mut response =
                    json!({"choices":[{"delta":{"content":"reply"},"finish_reason":"stop"}]});
                if request != 2 {
                    response["usage"] = json!({"prompt_tokens":1000,"completion_tokens":10});
                    if request != 1 {
                        response["usage"]["prompt_tokens_details"] =
                            json!({"cached_tokens":if request == 0 { 921 } else { 0 }});
                    }
                }
                (
                    [("content-type", "text/event-stream")],
                    format!("data: {response}\n\ndata: [DONE]\n\n"),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let home = tempfile::tempdir().unwrap();
    super::super::config::load(home.path()).await.unwrap();
    let directory = home.path().join(".config/sparrow");
    let config = cfg(&["a/gpt-5"]);
    let mut models = models();
    models.providers.get_mut("a").unwrap().base_url = base;
    tokio::fs::write(
        directory.join("config.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .await
    .unwrap();
    tokio::fs::write(
        directory.join("models.json"),
        serde_json::to_vec(&models).unwrap(),
    )
    .await
    .unwrap();
    let service = Service::new(home.path().into(), home.path().into()).unwrap();
    service.call("agent.initialize", json!({})).await.unwrap();
    assert_eq!(service.state().await.unwrap().cache_hit_rate, None);
    for expected in [Some(92.1), Some(0.0), Some(0.0), Some(0.0)] {
        service
            .call("agent.prompt", json!({"text":"hello"}))
            .await
            .unwrap();
        let mut changes = service.subscribe();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while service.state().await.unwrap().busy {
                changes.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        let state = service.state().await.unwrap();
        assert!(state.error.is_none(), "{:?}", state.error);
        if let Some(expected) = expected {
            assert!((state.cache_hit_rate.unwrap() - expected).abs() < 1e-8);
        } else {
            assert_eq!(state.cache_hit_rate, None);
        }
        assert_eq!(
            serde_json::to_value(&state).unwrap()["cacheHitRate"],
            json!(state.cache_hit_rate)
        );
    }
    let before = service.state().await.unwrap();
    service.close().await.unwrap();
    let resumed = Service::new(home.path().into(), home.path().into()).unwrap();
    resumed
        .call("agent.initialize", json!({"resume":true}))
        .await
        .unwrap();
    assert_eq!(resumed.state().await.unwrap().session_id, before.session_id);
    assert_eq!(resumed.state().await.unwrap().cache_hit_rate, Some(0.0));
    resumed.call("session.new", json!({})).await.unwrap();
    assert_eq!(resumed.state().await.unwrap().cache_hit_rate, None);
    resumed.close().await.unwrap();
    server.abort();
}
#[tokio::test]
async fn scoped_startup_and_reload_do_not_rewrite_user_files_and_reject_invalid_types() {
    let home = tempfile::tempdir().unwrap();
    super::super::config::load(home.path()).await.unwrap();
    let path = home.path().join(".config/sparrow/config.json");
    let bytes = br#"{"enabledModels":["openai-codex/gpt-5.3-codex-spark:high"]}"#;
    tokio::fs::write(&path, bytes).await.unwrap();
    for (config, models) in [
        super::super::config::load(home.path()).await.unwrap(),
        super::super::config::reload(home.path()).await.unwrap(),
    ] {
        let selection = models.default_selection(&config).unwrap();
        assert_eq!(selection.provider, "openai-codex");
        assert_eq!(selection.model.id, "gpt-5.3-codex-spark");
        assert_eq!(selection.thinking, "high");
    }
    assert_eq!(tokio::fs::read(&path).await.unwrap(), bytes);
    for value in [Value::Null, json!("gpt-*"), json!([7])] {
        tokio::fs::write(
            &path,
            serde_json::to_vec(&json!({"enabledModels":value})).unwrap(),
        )
        .await
        .unwrap();
        assert!(super::super::config::reload(home.path()).await.is_err());
    }
}
