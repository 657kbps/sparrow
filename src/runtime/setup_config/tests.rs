use super::*;
use std::sync::Arc;
use tokio::sync::Mutex;

fn sample_model(id: &str, name: &str, max_tokens: u64) -> Model {
    Model {
        id: id.into(),
        name: name.into(),
        reasoning: false,
        context_window: 32768,
        auto_compact_token_limit: None,
        effective_context_window_percent: 90,
        max_tokens,
        input: vec!["text".into()],
        thinking_level_map: BTreeMap::new(),
        input_limits: None,
    }
}

#[tokio::test]
async fn needed_identifies_missing_and_existing_configurations() {
    let home = tempfile::tempdir().unwrap();

    // 1. Fresh directory: models.json missing -> needed
    assert!(needed(home.path()).await.unwrap());

    // 2. config.json present, but models.json missing -> needed
    let sparrow_dir = home.path().join(".config/sparrow");
    tokio::fs::create_dir_all(&sparrow_dir).await.unwrap();
    tokio::fs::write(
        sparrow_dir.join("config.json"),
        br#"{"defaultModel":"deepseek/flash/off"}"#,
    )
    .await
    .unwrap();
    assert!(needed(home.path()).await.unwrap());

    // 3. models.json present, config.json removed -> NOT needed
    tokio::fs::remove_file(sparrow_dir.join("config.json"))
        .await
        .unwrap();
    tokio::fs::write(
        sparrow_dir.join("models.json"),
        br#"{"providers":{"test":{"api":"openai-completions","baseUrl":"http://localhost","models":[]}}}"#,
    )
    .await
    .unwrap();
    assert!(!needed(home.path()).await.unwrap());

    // 4. Both present -> NOT needed
    tokio::fs::write(
        sparrow_dir.join("config.json"),
        br#"{"defaultModel":"test/m1/off"}"#,
    )
    .await
    .unwrap();
    assert!(!needed(home.path()).await.unwrap());
}

#[tokio::test]
async fn dangling_models_symlink_is_existing_configuration() {
    let home = tempfile::tempdir().unwrap();
    let directory = home.path().join(".config/sparrow");
    std::fs::create_dir_all(&directory).unwrap();
    std::os::unix::fs::symlink("missing-models.json", directory.join("models.json")).unwrap();
    assert!(!needed(home.path()).await.unwrap());
}

#[test]
fn provider_normalizes_valid_inputs_and_env_references() {
    let openai = provider(
        "openai",
        "https://api.openai.com/v1",
        "openai-completions",
        "sk-secret",
    )
    .unwrap();
    assert_eq!(openai.rig_provider.as_deref(), Some("openai"));
    assert_eq!(openai.api, "openai-completions");
    assert_eq!(openai.base_url, "https://api.openai.com/v1");
    assert_eq!(openai.api_key.as_deref(), Some("sk-secret"));

    let responses = provider("resp", "http://127.0.0.1:8000/", "openai-responses", "").unwrap();
    assert_eq!(responses.api, "openai-responses");
    assert_eq!(responses.base_url, "http://127.0.0.1:8000");
    assert_eq!(responses.api_key, None);

    for env_ref in ["$OPENAI_API_KEY", "${MY_KEY_2}"] {
        let p = provider("p", "http://localhost", "openai-completions", env_ref).unwrap();
        assert_eq!(p.api_key.as_deref(), Some(env_ref));
    }

    let slashed = provider("my/provider", "http://localhost", "openai-completions", "").unwrap();
    assert_eq!(slashed.rig_provider.as_deref(), Some("openai"));

    let anthropic = provider(
        "claude",
        "https://api.anthropic.com/",
        "anthropic-messages",
        "$ANTHROPIC_API_KEY",
    )
    .unwrap();
    assert_eq!(anthropic.rig_provider.as_deref(), Some("anthropic"));
    assert_eq!(anthropic.api, "anthropic-messages");
    assert_eq!(anthropic.base_url, "https://api.anthropic.com");
    assert_eq!(anthropic.api_key.as_deref(), Some("$ANTHROPIC_API_KEY"));
}

#[test]
fn provider_rejects_invalid_api_key_references() {
    for key in ["!cmd", "$1INVALID", "$INVALID-CHAR", "${UNCLOSED"] {
        assert!(
            provider("p", "http://localhost", "openai-completions", key).is_err(),
            "key {key:?} must be rejected"
        );
    }
}

#[test]
fn provider_rejects_invalid_names() {
    for name in ["", "   ", " name", "<provider>", "prov\x00name"] {
        assert!(
            provider(name, "http://localhost", "openai-completions", "").is_err(),
            "provider name {name:?} must be rejected"
        );
    }
}

#[test]
fn provider_rejects_invalid_urls() {
    for url in [
        "ftp://example.com",
        "http://user:pass@example.com",
        "http://example.com?q=1",
        "http://example.com#fragment",
        "not-a-url",
    ] {
        assert!(
            provider("p", url, "openai-completions", "").is_err(),
            "URL {url:?} must be rejected"
        );
    }
}

#[test]
fn provider_rejects_unsupported_apis() {
    for api in ["openai-codex-responses", "gemini-generate-content"] {
        assert!(
            provider("p", "http://localhost", api, "").is_err(),
            "API {api:?} must be rejected"
        );
    }
}

#[tokio::test]
async fn discover_models_mock_flow_and_defaults() {
    let auth_received = Arc::new(Mutex::new(None));
    let path_received = Arc::new(Mutex::new(None));
    let auth_clone = auth_received.clone();
    let path_clone = path_received.clone();

    let app = axum::Router::new().route(
        "/custom/models",
        axum::routing::get(move |headers: axum::http::HeaderMap| {
            let auth_clone = auth_clone.clone();
            let path_clone = path_clone.clone();
            async move {
                *auth_clone.lock().await = headers
                    .get(axum::http::header::AUTHORIZATION)
                    .and_then(|h| h.to_str().ok())
                    .map(String::from);
                *path_clone.lock().await = Some("/custom/models".to_string());

                axum::Json(json!({
                    "object": "list",
                    "data": [
                        {"id": "gpt-4o"},
                        {
                            "id": "reasoning-model",
                            "name": "Custom Reasoning",
                            "contextWindow": 128000,
                            "maxTokens": 16384,
                            "reasoning": true,
                            "input": ["text", "image"]
                        },
                        {"id": "gpt-4o"} // Duplicate, should be deduplicated
                    ]
                }))
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let base_url = format!("http://{addr}/custom");
    let prov = provider("test-prov", &base_url, "openai-completions", "test-secret").unwrap();

    let models = discover(&prov).await.unwrap();
    server.abort();
    let _ = server.await;

    assert_eq!(
        *auth_received.lock().await,
        Some("Bearer test-secret".to_string())
    );
    assert_eq!(
        *path_received.lock().await,
        Some("/custom/models".to_string())
    );
    assert_eq!(models.len(), 2);

    let m0 = &models[0];
    assert_eq!(m0.id, "gpt-4o");
    assert_eq!(m0.name, "gpt-4o");
    assert_eq!(m0.context_window, 32768);
    assert_eq!(m0.max_tokens, 4096);
    assert!(!m0.reasoning);
    assert_eq!(m0.input, vec!["text".to_string()]);

    let m1 = &models[1];
    assert_eq!(m1.id, "reasoning-model");
    assert_eq!(m1.name, "Custom Reasoning");
    assert_eq!(m1.context_window, 128000);
    assert_eq!(m1.max_tokens, 16384);
    assert!(m1.reasoning);
    assert_eq!(m1.input, vec!["text".to_string(), "image".to_string()]);
}

#[tokio::test]
async fn discover_omits_upstream_response_body_on_http_error() {
    let app = axum::Router::new().route(
        "/error/models",
        axum::routing::get(|| async {
            (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "sensitive_stack_trace_token_12345",
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let prov = provider(
        "p",
        &format!("http://{addr}/error"),
        "openai-completions",
        "sec",
    )
    .unwrap();
    let err = discover(&prov).await.unwrap_err();
    assert!(err.to_string().contains("500"));
    assert!(
        !err.to_string()
            .contains("sensitive_stack_trace_token_12345")
    );

    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn discover_rejects_redirects_to_protect_credentials() {
    let app = axum::Router::new().route(
        "/redirect/models",
        axum::routing::get(|| async {
            (
                axum::http::StatusCode::FOUND,
                [(
                    axum::http::header::LOCATION,
                    "http://127.0.0.1/other/models",
                )],
                "Redirecting",
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let prov = provider(
        "p",
        &format!("http://{addr}/redirect"),
        "openai-completions",
        "sec",
    )
    .unwrap();
    let err = discover(&prov).await.unwrap_err();
    assert!(err.to_string().contains("302"));

    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn discover_rejects_unbounded_empty_and_invalid_catalog_responses() {
    let app = axum::Router::new()
        .route(
            "/empty/models",
            axum::routing::get(|| async { axum::Json(json!({"data": []})) }),
        )
        .route(
            "/too-many/models",
            axum::routing::get(|| async {
                axum::Json(json!({"data": vec![json!({"id": "model"}); 1025]}))
            }),
        )
        .route(
            "/oversized/models",
            axum::routing::get(|| async { "x".repeat(DISCOVERY_BODY_LIMIT + 1) }),
        )
        .route(
            "/invalid-id/models",
            axum::routing::get(|| async { axum::Json(json!({"data": [{"id": "<bracketed>"}]})) }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    for path in ["empty", "invalid-id", "too-many", "oversized"] {
        let prov = provider(
            "p",
            &format!("http://{addr}/{path}"),
            "openai-completions",
            "",
        )
        .unwrap();
        assert!(
            discover(&prov).await.is_err(),
            "invalid discovery payload accepted: {path}"
        );
    }

    server.abort();
    let _ = server.await;
}

#[test]
fn documents_rejects_invalid_selection_counts() {
    let mut prov = provider(
        "my/provider",
        "http://localhost:8080/v1",
        "openai-completions",
        "key",
    )
    .unwrap();
    prov.models = vec![
        sample_model("plain-model", "Plain Model", 4096),
        sample_model("org/namespaced-model", "Namespaced", 8192),
    ];

    assert!(documents("my/provider", prov.clone(), &[true]).is_err());
    assert!(documents("my/provider", prov, &[false, false]).is_err());
}

#[test]
fn documents_exact_selection_references_and_defaults() {
    let mut prov = provider(
        "my/provider",
        "http://localhost:8080/v1",
        "openai-completions",
        "key",
    )
    .unwrap();
    prov.models = vec![
        sample_model("plain-model", "Plain Model", 4096),
        sample_model("org/namespaced-model", "Namespaced", 8192),
    ];

    let (config, models_doc) = documents("my/provider", prov.clone(), &[false, true]).unwrap();
    assert_eq!(
        config.default_model,
        "<my/provider>/<org/namespaced-model>/off"
    );
    assert_eq!(
        config.enabled_models,
        vec!["<my/provider>/<org/namespaced-model>"]
    );
    assert_eq!(
        models_doc["providers"]["my/provider"]["models"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let (config, _) = documents("my/provider", prov, &[true, true]).unwrap();
    assert_eq!(config.default_model, "<my/provider>/plain-model/off");
    assert_eq!(
        config.enabled_models,
        vec![
            "<my/provider>/plain-model",
            "<my/provider>/<org/namespaced-model>"
        ]
    );
}

fn setup_document_fixture() -> (Config, Value) {
    let mut prov = provider(
        "custom-prov",
        "http://127.0.0.1:8080",
        "openai-completions",
        "test-key",
    )
    .unwrap();
    prov.models = vec![sample_model("test-model", "Test Model", 4096)];
    documents("custom-prov", prov, &[true]).unwrap()
}

#[tokio::test]
async fn save_persists_atomically_preserves_existing_config_and_round_trips() {
    let home = tempfile::tempdir().unwrap();
    let (config, models_doc) = setup_document_fixture();

    let dir = home.path().join(".config/sparrow");
    tokio::fs::create_dir_all(&dir).await.unwrap();
    let pre_config = json!({
        "agent": {"requestTimeoutMs": 77777},
        "customPreservedSetting": "preserved-value"
    });
    tokio::fs::write(
        dir.join("config.json"),
        serde_json::to_vec(&pre_config).unwrap(),
    )
    .await
    .unwrap();

    assert!(needed(home.path()).await.unwrap());
    save(home.path(), &config, &models_doc).await.unwrap();
    assert!(!needed(home.path()).await.unwrap());

    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(dir.join("config.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(dir.join("models.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );

    let saved_config: Value =
        serde_json::from_slice(&tokio::fs::read(dir.join("config.json")).await.unwrap()).unwrap();
    assert_eq!(saved_config["agent"]["requestTimeoutMs"], 77777);
    assert_eq!(saved_config["customPreservedSetting"], "preserved-value");
    assert_eq!(saved_config["defaultModel"], "custom-prov/test-model/off");
    assert_eq!(
        saved_config["enabledModels"],
        json!(["custom-prov/test-model"])
    );

    let (loaded_cfg, loaded_models) = crate::core::config::load(home.path()).await.unwrap();
    assert_eq!(loaded_cfg.default_model, "custom-prov/test-model/off");
    let selection = loaded_models.default_selection(&loaded_cfg).unwrap();
    assert_eq!(selection.provider, "custom-prov");
    assert_eq!(selection.model.id, "test-model");
    assert_eq!(selection.thinking, "off");
}

#[tokio::test]
async fn save_fails_when_setup_lock_is_held() {
    let home = tempfile::tempdir().unwrap();
    let (config, models_doc) = setup_document_fixture();
    let dir = home.path().join(".config/sparrow");
    tokio::fs::create_dir_all(&dir).await.unwrap();
    let pre_config = json!({"agent": {"requestTimeoutMs": 77777}});
    tokio::fs::write(
        dir.join("config.json"),
        serde_json::to_vec(&pre_config).unwrap(),
    )
    .await
    .unwrap();

    let lock = SetupLock::try_acquire(
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join(".setup.lock"))
            .unwrap(),
    )
    .unwrap();
    assert!(save(home.path(), &config, &models_doc).await.is_err());
    assert_eq!(
        serde_json::from_slice::<Value>(&tokio::fs::read(dir.join("config.json")).await.unwrap())
            .unwrap(),
        pre_config
    );
    assert!(!dir.join("models.json").exists());
    drop(lock);
}

#[tokio::test]
async fn save_refuses_to_clobber_existing_models_or_config() {
    let home = tempfile::tempdir().unwrap();
    let (config, models_doc) = setup_document_fixture();
    save(home.path(), &config, &models_doc).await.unwrap();

    let dir = home.path().join(".config/sparrow");
    let config_before = tokio::fs::read(dir.join("config.json")).await.unwrap();
    let models_before = tokio::fs::read(dir.join("models.json")).await.unwrap();
    let different_config = Config {
        default_model: "custom-prov/test-model/off".into(),
        enabled_models: vec![],
        ..config
    };
    assert!(
        save(home.path(), &different_config, &models_doc)
            .await
            .is_err()
    );
    assert_eq!(
        tokio::fs::read(dir.join("config.json")).await.unwrap(),
        config_before
    );
    assert_eq!(
        tokio::fs::read(dir.join("models.json")).await.unwrap(),
        models_before
    );
}

#[tokio::test]
async fn save_manual_writes_pending_marker_without_touching_config() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".config/sparrow");
    tokio::fs::create_dir_all(&dir).await.unwrap();

    let config_bytes = serde_json::to_vec_pretty(&json!({
        "agent": {"requestTimeoutMs": 88888},
        "customGlobal": "keep-me"
    }))
    .unwrap();
    tokio::fs::write(dir.join("config.json"), &config_bytes)
        .await
        .unwrap();

    let prov = provider(
        "manual-prov",
        "http://127.0.0.1:8000/models",
        "openai-completions",
        "test-key",
    )
    .unwrap();
    save_manual(home.path(), "manual-prov", prov).await.unwrap();

    assert_eq!(
        tokio::fs::read(dir.join("config.json")).await.unwrap(),
        config_bytes
    );

    let models_content: Value =
        serde_json::from_slice(&tokio::fs::read(dir.join("models.json")).await.unwrap()).unwrap();
    assert_eq!(models_content["setupPendingProvider"], "manual-prov");
    assert_eq!(
        models_content["providers"]["manual-prov"]["baseUrl"],
        "http://127.0.0.1:8000"
    );

    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(dir.join("models.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[tokio::test]
async fn save_manual_rejects_non_empty_models_and_existing_models_file() {
    let home = tempfile::tempdir().unwrap();
    let prov = provider(
        "manual-prov",
        "http://127.0.0.1:8000/models",
        "openai-completions",
        "test-key",
    )
    .unwrap();

    let mut invalid_prov = prov.clone();
    invalid_prov.models = vec![sample_model("m", "m", 4096)];
    assert!(
        save_manual(home.path(), "manual-prov", invalid_prov)
            .await
            .is_err()
    );

    save_manual(home.path(), "manual-prov", prov.clone())
        .await
        .unwrap();
    assert!(save_manual(home.path(), "manual-prov", prov).await.is_err());
}

#[tokio::test]
async fn pending_manual_resolves_absent_pending_and_completed_states() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".config/sparrow");

    assert_eq!(pending_manual(home.path()).await.unwrap(), None);

    tokio::fs::create_dir_all(&dir).await.unwrap();
    for (document, expected) in [
        (
            br#"{"providers":{"p":{"api":"openai-completions","baseUrl":"http://localhost","models":[]}}}"#.as_slice(),
            None,
        ),
        (
            br#"{"setupPendingProvider":"my-p","providers":{"my-p":{"api":"openai-completions","baseUrl":"http://localhost","models":[]}}}"#.as_slice(),
            Some("my-p".to_string()),
        ),
        (
            br#"{"setupPendingProvider":"my-p","providers":{"my-p":{"api":"openai-completions","baseUrl":"http://localhost","models":[{"id":"m1","name":"m1","reasoning":false,"contextWindow":4096,"maxTokens":1024}]}}}"#.as_slice(),
            None,
        ),
    ] {
        tokio::fs::write(dir.join("models.json"), document)
            .await
            .unwrap();
        assert_eq!(pending_manual(home.path()).await.unwrap(), expected);
    }
}

#[tokio::test]
async fn pending_manual_rejects_malformed_markers_and_missing_providers() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".config/sparrow");
    tokio::fs::create_dir_all(&dir).await.unwrap();

    for payload in [
        serde_json::to_vec(&json!({"setupPendingProvider": "missing-p", "providers": {}})).unwrap(),
        serde_json::to_vec(&json!({
            "setupPendingProvider": "my-p",
            "providers": {"my-p": {"api": "openai-completions", "baseUrl": "http://localhost"}}
        }))
        .unwrap(),
        serde_json::to_vec(&json!({"setupPendingProvider": 123, "providers": {}})).unwrap(),
        serde_json::to_vec(&json!({"setupPendingProvider": Value::Null, "providers": {}})).unwrap(),
        serde_json::to_vec(&json!({"setupPendingProvider": "", "providers": {}})).unwrap(),
        serde_json::to_vec(&json!({"setupPendingProvider": " p ", "providers": {}})).unwrap(),
    ] {
        tokio::fs::write(dir.join("models.json"), payload)
            .await
            .unwrap();
        assert!(pending_manual(home.path()).await.is_err());
    }
}

#[test]
fn normalized_bases_preserve_proxy_prefixes_and_follow_sdk_paths() {
    for (dialect, path, expected) in [
        ("openai", "", ""),
        ("openai", "/models/", ""),
        ("openai", "/proxy/v1/models", "/proxy/v1"),
        ("openai", "/proxy/v1/", "/proxy/v1"),
        ("together", "/proxy", "/proxy"),
        ("together", "/proxy/v1/", "/proxy"),
        ("together", "/proxy/models", "/proxy"),
        ("together", "/proxy/v1/models/", "/proxy"),
        ("together", "/proxy/v10", "/proxy/v10"),
        ("together", "/proxy%20prefix/v1/models", "/proxy%20prefix"),
    ] {
        let mut provider = provider(
            "test",
            &format!("https://example.com{path}"),
            "openai-completions",
            "",
        )
        .unwrap();
        provider.rig_provider = Some(dialect.into());
        assert_eq!(
            normalized_base_url(&provider).unwrap(),
            format!("https://example.com{expected}"),
            "{dialect}: {path}"
        );
    }
}

#[tokio::test]
async fn discovery_saved_base_url_matches_completion_requests() {
    use rig_core::{
        completion::CompletionRequest,
        providers::openai::{Route, wire::OpenAiWire},
        wire::{Mode, Wire},
    };

    let app = axum::Router::new().route(
        "/proxy/v1/models",
        axum::routing::get(|headers: axum::http::HeaderMap| async move {
            assert_eq!(headers["authorization"], "Bearer together-key");
            axum::Json(json!({"data": [{"id": "model"}]}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    for (dialect, api, prefix, saved_prefix, completion_path) in [
        (
            "together/openai",
            "openai-completions",
            "proxy",
            "proxy",
            "/proxy/v1/chat/completions",
        ),
        (
            "together/openai",
            "openai-completions",
            "proxy/v1",
            "proxy",
            "/proxy/v1/chat/completions",
        ),
        (
            "together/openai",
            "openai-completions",
            "proxy/v1/models/",
            "proxy",
            "/proxy/v1/chat/completions",
        ),
        (
            "openai",
            "openai-completions",
            "proxy/v1/models",
            "proxy/v1",
            "/proxy/v1/chat/completions",
        ),
        (
            "openai",
            "openai-responses",
            "proxy/v1/models/",
            "proxy/v1",
            "/proxy/v1/responses",
        ),
        (
            "xai",
            "openai-responses",
            "proxy/v1/models",
            "proxy",
            "/proxy/v1/responses",
        ),
    ] {
        let home = tempfile::tempdir().unwrap();
        let mut provider = provider(
            "test",
            &format!("http://{addr}/{prefix}"),
            api,
            "together-key",
        )
        .unwrap();
        provider.rig_provider = Some(dialect.into());
        provider.models = discover(&provider).await.unwrap();
        assert_eq!(provider.models[0].id, "model");

        let (config, document) = documents("test", provider, &[true]).unwrap();
        save(home.path(), &config, &document).await.unwrap();
        let (config, models) = crate::core::config::load(home.path()).await.unwrap();
        let selection = models.default_selection(&config).unwrap();
        let provider = &models.providers[&selection.provider];
        assert_eq!(
            provider.base_url,
            format!("http://{addr}/{saved_prefix}"),
            "{dialect}: {prefix}"
        );

        // Use the reloaded base and the same Rig routing as the runtime.
        let protocol = crate::core::provider_registry::Protocol::parse(api).unwrap();
        let route = if api == "openai-completions" {
            Route::Chat
        } else {
            Route::Responses
        };
        let rig_core::providers::registry::ProviderConfig::OpenAi(config) =
            crate::core::provider_registry::config(dialect, protocol, "together-key").unwrap()
        else {
            panic!("expected OpenAi config for {dialect}");
        };
        let config = config.with_base_url(&provider.base_url).with_route(route);
        let encoded = OpenAiWire::new(config, &selection.model.id)
            .encode(CompletionRequest::new("hello"), Mode::Streaming)
            .unwrap();
        assert_eq!(encoded.request.uri().path(), completion_path);
    }
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn discover_anthropic_paginates_uses_x_api_key_normalizes_urls_and_reads_display_name() {
    let seen_headers = Arc::new(Mutex::new(Vec::new()));
    let seen_paths = Arc::new(Mutex::new(Vec::new()));
    let headers_clone = seen_headers.clone();
    let paths_clone = seen_paths.clone();

    let app = axum::Router::new().route(
        "/gateway/v1/models",
        axum::routing::get(
            move |headers: axum::http::HeaderMap, uri: axum::http::Uri| {
                let headers_clone = headers_clone.clone();
                let paths_clone = paths_clone.clone();
                async move {
                    let api_key = headers
                        .get("x-api-key")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    let version = headers
                        .get("anthropic-version")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    headers_clone.lock().await.push((api_key, version));
                    let query = uri.query().unwrap_or("");
                    paths_clone.lock().await.push(uri.to_string());
                    if query.contains("after_id=claude-sonnet-4-6") {
                        axum::Json(json!({
                            "data": [{
                                "id": "claude-haiku-4-5",
                                "display_name": "Claude Haiku 4.5"
                            }],
                            "has_more": false,
                            "first_id": "claude-haiku-4-5",
                            "last_id": "claude-haiku-4-5"
                        }))
                    } else {
                        axum::Json(json!({
                            "data": [{
                                "id": "claude-sonnet-4-6",
                                "display_name": "Claude Sonnet 4.6"
                            }],
                            "has_more": true,
                            "first_id": "claude-sonnet-4-6",
                            "last_id": "claude-sonnet-4-6"
                        }))
                    }
                }
            },
        ),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    for input_url in [
        format!("http://{addr}/gateway"),
        format!("http://{addr}/gateway/v1"),
        format!("http://{addr}/gateway/v1/models"),
        format!("http://{addr}/gateway/v1/messages"),
    ] {
        seen_headers.lock().await.clear();
        seen_paths.lock().await.clear();
        let prov = provider("claude", &input_url, "anthropic-messages", "sk-ant-test").unwrap();
        let discovered = discover(&prov).await.unwrap();
        assert_eq!(discovered.len(), 2);
        assert_eq!(discovered[0].id, "claude-sonnet-4-6");
        assert_eq!(discovered[0].name, "Claude Sonnet 4.6");
        assert_eq!(discovered[1].id, "claude-haiku-4-5");
        assert_eq!(discovered[1].name, "Claude Haiku 4.5");

        let headers = seen_headers.lock().await.clone();
        assert_eq!(headers.len(), 2);
        assert_eq!(
            headers[0],
            (Some("sk-ant-test".into()), Some("2023-06-01".into()))
        );
        let paths = seen_paths.lock().await.clone();
        assert_eq!(paths[0], "/gateway/v1/models");
        assert_eq!(paths[1], "/gateway/v1/models?after_id=claude-sonnet-4-6");

        let (_, saved) = documents(
            "claude",
            {
                let mut p = prov.clone();
                p.models = discovered;
                p
            },
            &[true, false],
        )
        .unwrap();
        assert_eq!(
            saved["providers"]["claude"]["baseUrl"],
            format!("http://{addr}/gateway")
        );
    }

    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn discover_quirks_azure() {
    let auth_received = Arc::new(Mutex::new(None));
    let path_received = Arc::new(Mutex::new(None));
    let auth_clone = auth_received.clone();
    let path_clone = path_received.clone();

    let app = axum::Router::new().route(
        "/openai/models",
        axum::routing::get(
            move |headers: axum::http::HeaderMap, uri: axum::http::Uri| {
                let auth_clone = auth_clone.clone();
                let path_clone = path_clone.clone();
                async move {
                    *auth_clone.lock().await = headers
                        .get("api-key")
                        .and_then(|h| h.to_str().ok())
                        .map(String::from);
                    *path_clone.lock().await = Some(uri.to_string());

                    axum::Json(json!({
                        "data": [{"id": "azure-gpt-4o"}]
                    }))
                }
            },
        ),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut azure_prov = provider(
        "azure-test",
        &format!("http://{addr}/openai"),
        "openai-completions",
        "azure-secret",
    )
    .unwrap();
    azure_prov.rig_provider = Some("azure".into());

    let models = discover(&azure_prov).await.unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "azure-gpt-4o");
    assert_eq!(
        *auth_received.lock().await,
        Some("azure-secret".to_string())
    );
    assert!(
        path_received
            .lock()
            .await
            .as_ref()
            .unwrap()
            .contains("api-version=")
    );

    let mut prov_trailing = provider(
        "trail",
        &format!("http://{addr}/openai/models"),
        "openai-completions",
        "azure-secret",
    )
    .unwrap();
    prov_trailing.rig_provider = Some("azure".into());
    let models_trailing = discover(&prov_trailing).await.unwrap();
    assert_eq!(models_trailing.len(), 1);

    server.abort();
    let _ = server.await;
}

/// Duplicates the setup lock's descriptor, like a child forked by a concurrent
/// test that has not `exec`ed yet: both copies share one open file description,
/// so closing just one of them cannot end the critical section.
fn duplicate_setup_lock(lock: &SetupLock) -> std::fs::File {
    lock.0.try_clone().unwrap()
}

/// Opens `.setup.lock` without taking the lock, to probe the file directly.
fn open_setup_lock(dir: &Path) -> std::fs::File {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.join(".setup.lock"))
        .unwrap()
}

// Regression: the lock used to be released only by `close()`. A descriptor
// duplicate inherited by a concurrent test's fork/exec window kept the open
// file description (and therefore the flock) alive, so the next `save()` failed
// with EWOULDBLOCK even after the guard was dropped -- the intermittent failure
// of `save_atomic_persistence_permissions_and_no_clobber`. `Drop` now unlocks
// explicitly, which releases the whole description regardless of duplicates.
// Unix-only: this asserts `flock` open-file-description semantics.
#[tokio::test]
async fn setup_lock_release_is_explicit_even_when_the_descriptor_was_duplicated() {
    let home = tempfile::tempdir().unwrap();
    let (directory, lock) = prepare_setup_dir_and_lock(home.path()).await.unwrap();
    let inherited = duplicate_setup_lock(&lock);

    assert!(prepare_setup_dir_and_lock(home.path()).await.is_err());

    drop(lock);
    if let Err(error) = prepare_setup_dir_and_lock(home.path()).await {
        panic!("setup lock stayed held after the guard was dropped: {error:#}");
    }
    drop(inherited);
    assert!(directory.join(".setup.lock").exists());
}

const HOLDER_ROLE: &str = "SPARROW_TEST_SETUP_LOCK_HOLDER";
const HOLDER_HOME: &str = "SPARROW_TEST_SETUP_LOCK_HOME";
const HOLDER_TEST: &str = "runtime::setup_config::tests::setup_lock_holder_helper";

/// Child-side helper for the cross-process mutual-exclusion test below.
#[test]
fn setup_lock_holder_helper() {
    if std::env::var_os(HOLDER_ROLE).is_none() {
        return;
    }
    use std::io::Write;
    let home = std::path::PathBuf::from(std::env::var_os(HOLDER_HOME).unwrap());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let guard = runtime.block_on(prepare_setup_dir_and_lock(&home)).unwrap();
    println!("setup-lock-held");
    std::io::stdout().flush().unwrap();
    let mut sink = Vec::new();
    let _ = std::io::Read::read_to_end(&mut std::io::stdin(), &mut sink);
    drop(guard);
}

/// Kills and reaps the helper child even if the parent assertion panics.
struct HolderChild(std::process::Child);
impl Drop for HolderChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// Cross-process mutual exclusion must keep working, and a guard's unlock must
// never release another process's lock.
#[test]
fn setup_lock_rejects_a_live_holder_in_another_process() {
    use std::io::BufRead;
    let home = tempfile::tempdir().unwrap();
    let mut child = HolderChild(
        std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", HOLDER_TEST, "--nocapture"])
            .env(HOLDER_ROLE, "1")
            .env(HOLDER_HOME, home.path())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut stdout = std::io::BufReader::new(child.0.stdout.take().unwrap());
    let mut line = String::new();
    loop {
        line.clear();
        assert!(
            stdout.read_line(&mut line).unwrap() > 0,
            "setup lock holder exited before taking the lock"
        );
        if line.contains("setup-lock-held") {
            break;
        }
    }

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let error = runtime
        .block_on(prepare_setup_dir_and_lock(home.path()))
        .err()
        .expect("a live holder in another process must exclude this wizard");
    assert!(
        error
            .to_string()
            .contains("Another setup is saving configuration")
    );

    let interloper = open_setup_lock(&home.path().join(".config/sparrow"));
    let _ = interloper.unlock();
    assert!(
        runtime
            .block_on(prepare_setup_dir_and_lock(home.path()))
            .is_err(),
        "unlocking a non-owning descriptor released another process's lock"
    );
    drop(interloper);

    drop(child.0.stdin.take());
    assert!(child.0.wait().unwrap().success());
    runtime
        .block_on(prepare_setup_dir_and_lock(home.path()))
        .expect("lock must be released after the holder exits");
}
