use super::*;
use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode},
    routing::get,
};
use std::{collections::VecDeque, sync::Arc};

fn wire(id: &str) -> Value {
    json!({"id":id,"name":id,"provider":"openai-codex","api":"openai-codex-responses","reasoning":true,
        "contextWindow":272000,"maxTokens":128000,"input":["text","image"],
        "thinkingLevelMap":{"off":null,"minimal":"low","xhigh":"xhigh"},
        "compat":{"supportsOpenAIGrammarTools":true,"futureCapability":true},
        "inputLimits":{"maxRequestBytes":100,"images":{"maxPerRequest":5,"resize":{"maxWidth":1000,"futureField":true}}}})
}
struct Mock {
    settings: CatalogConfig,
    requests: Arc<Mutex<Vec<HeaderMap>>>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Mock {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn mock(replies: Vec<(StatusCode, Value, Option<&str>)>) -> Mock {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let responses = Arc::new(Mutex::new(
        replies
            .into_iter()
            .map(|(status, body, etag)| (status, body, etag.map(String::from)))
            .collect::<VecDeque<_>>(),
    ));
    let seen = requests.clone();
    let replies = responses.clone();
    let router = Router::new().route(
        "/api/models/providers/openai-codex",
        get(move |headers: HeaderMap| {
            let requests = seen.clone();
            let replies = replies.clone();
            async move {
                requests.lock().await.push(headers);
                let (status, body, etag) = replies.lock().await.pop_front().unwrap_or((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Value::Null,
                    None,
                ));
                let mut headers = HeaderMap::new();
                if let Some(etag) = etag {
                    headers.insert("etag", etag.parse().unwrap());
                }
                (status, headers, Json(body))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let settings = CatalogConfig {
        enabled: true,
        base_url: format!("http://{}", listener.local_addr().unwrap()),
    };
    Mock {
        settings,
        requests,
        task: tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        }),
    }
}
async fn seed(home: &Path, settings: &CatalogConfig, checked_at: u64, id: &str) {
    persist(
        home,
        &Cached {
            version: 1,
            source: endpoint(settings).unwrap().to_string(),
            checked_at,
            etag: Some("\"v1\"".into()),
            models: parse(json!([wire(id)])).unwrap(),
        },
    )
    .await
    .unwrap();
}
#[test]
fn normalizes_pi_maps_capabilities_and_limits_without_accepting_remote_credentials() {
    for value in [
        json!([wire("test")]),
        json!({"models":[wire("test")]}),
        json!({"test":wire("test")}),
    ] {
        let models = parse(value).unwrap();
        let model = &models[0];
        assert!(!model.levels().iter().any(|level| level == "off"));
        assert_eq!(
            model.levels(),
            ["minimal", "low", "medium", "high", "xhigh"]
        );
        assert_eq!(model.effort("minimal"), "low");
        assert!(model.reasoning_effort("off").is_none());
        assert!(serde_json::to_value(model).unwrap().get("compat").is_none());
        let resize = model
            .input_limits
            .as_ref()
            .unwrap()
            .images
            .as_ref()
            .unwrap()
            .resize
            .as_ref()
            .unwrap();
        assert_eq!(resize.max_width, 1000);
        assert_eq!(resize.max_height, 2000);
    }
    let mut model = wire("test");
    model["thinkingLevelMap"]["off"] = json!("none");
    assert_eq!(
        parse(json!([model])).unwrap()[0].reasoning_effort("off"),
        Some("off")
    );
    let mut model = wire("test");
    model["baseUrl"] = json!("https://untrusted.invalid");
    model["apiKey"] = json!("remote-secret");
    assert!(
        !serde_json::to_value(parse(json!([model])).unwrap())
            .unwrap()
            .to_string()
            .contains("remote-secret")
    );
    for value in [
        json!([]),
        json!([wire("same"), wire("same")]),
        json!([{"id":"incomplete"}]),
    ] {
        assert!(parse(value).is_err());
    }
    for (field, value) in [
        ("api", json!("unknown")),
        ("provider", json!("other")),
        ("maxTokens", json!(0)),
        ("name", json!("bad\u{1b}")),
    ] {
        let mut model = wire("test");
        model[field] = value;
        assert!(parse(json!([model])).is_err());
    }
    let provider = builtin();
    assert_eq!(provider.api, API);
    assert!(provider.api_key.is_none());
    assert!(provider.models.len() > 1);
}
#[tokio::test]
async fn refresh_uses_ttl_etag_and_keeps_catalog_requests_anonymous() {
    let home = tempfile::tempdir().unwrap();
    let mock = mock(vec![
        (StatusCode::OK, json!([wire("remote")]), Some("\"v1\"")),
        (StatusCode::NOT_MODIFIED, Value::Null, None),
    ])
    .await;
    let catalog = Catalog::new(true).unwrap();
    let cancel = CancellationToken::new();
    assert!(
        catalog
            .refresh(home.path(), &mock.settings, false, &cancel)
            .await
            .unwrap()
    );
    assert!(
        !catalog
            .refresh(home.path(), &mock.settings, false, &cancel)
            .await
            .unwrap()
    );
    assert_eq!(mock.requests.lock().await.len(), 1);
    assert!(
        !catalog
            .refresh(home.path(), &mock.settings, true, &cancel)
            .await
            .unwrap()
    );
    let requests = mock.requests.lock().await;
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1]["if-none-match"], "\"v1\"");
    for headers in requests.iter() {
        assert!(headers.get("authorization").is_none());
        assert!(headers.get("chatgpt-account-id").is_none());
        assert!(headers.get("cookie").is_none());
        assert_eq!(headers["accept"], "application/json");
    }
    let models = compose(home.path(), &mock.settings, &json!({"providers":{}}))
        .await
        .unwrap();
    assert!(models.find(auth::PROVIDER, "remote").is_some());
}
#[tokio::test]
async fn old_cache_revalidates_and_network_failures_do_not_replace_good_bytes() {
    let home = tempfile::tempdir().unwrap();
    let mock = mock(vec![
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"private":"do not echo"}),
            None,
        ),
        (StatusCode::NOT_FOUND, Value::Null, None),
        (StatusCode::OK, json!([{"id":"broken"}]), Some("bad")),
    ])
    .await;
    seed(home.path(), &mock.settings, 0, "cached").await;
    let before = tokio::fs::read(cache_path(home.path())).await.unwrap();
    let catalog = Catalog::new(true).unwrap();
    let cancel = CancellationToken::new();
    let error = catalog
        .refresh(home.path(), &mock.settings, false, &cancel)
        .await
        .unwrap_err();
    assert!(!error.to_string().contains("do not echo"));
    // Failed checks back off instead of retrying on every model interaction.
    assert!(
        !catalog
            .refresh(home.path(), &mock.settings, false, &cancel)
            .await
            .unwrap()
    );
    for _ in 0..2 {
        assert!(
            catalog
                .refresh(home.path(), &mock.settings, true, &cancel)
                .await
                .is_err()
        );
    }
    assert_eq!(
        tokio::fs::read(cache_path(home.path())).await.unwrap(),
        before
    );
    assert!(
        compose(home.path(), &mock.settings, &json!({"providers":{}}))
            .await
            .unwrap()
            .find(auth::PROVIDER, "cached")
            .is_some()
    );
    assert_eq!(mock.requests.lock().await[0]["if-none-match"], "\"v1\"");
}
#[tokio::test]
async fn missing_corrupt_wrong_source_and_304_without_body_fall_back_to_builtin() {
    let home = tempfile::tempdir().unwrap();
    let settings = CatalogConfig::default();
    let overrides = json!({"providers":{}});
    assert!(
        compose(home.path(), &settings, &overrides)
            .await
            .unwrap()
            .find(auth::PROVIDER, "gpt-5.5")
            .is_some()
    );
    let directory = cache_path(home.path()).parent().unwrap().to_path_buf();
    tokio::fs::create_dir_all(directory).await.unwrap();
    tokio::fs::write(cache_path(home.path()), "invalid")
        .await
        .unwrap();
    assert!(compose(home.path(), &settings, &overrides).await.is_ok());
    let mock = mock(vec![(StatusCode::NOT_MODIFIED, Value::Null, None)]).await;
    assert!(
        Catalog::new(true)
            .unwrap()
            .refresh(home.path(), &mock.settings, true, &CancellationToken::new())
            .await
            .is_err()
    );
    assert!(mock.requests.lock().await[0].get("if-none-match").is_none());
    seed(
        home.path(),
        &mock.settings,
        super::super::session::now(),
        "wrong-source",
    )
    .await;
    assert!(
        compose(home.path(), &settings, &overrides)
            .await
            .unwrap()
            .find(auth::PROVIDER, "wrong-source")
            .is_none()
    );
    let mut disabled = mock.settings.clone();
    disabled.enabled = false;
    assert!(
        compose(home.path(), &disabled, &overrides)
            .await
            .unwrap()
            .find(auth::PROVIDER, "wrong-source")
            .is_some()
    );
    assert!(
        !Catalog::new(true)
            .unwrap()
            .refresh(home.path(), &disabled, true, &CancellationToken::new())
            .await
            .unwrap()
    );
}
#[tokio::test]
async fn user_overrides_are_additive_take_priority_and_remain_unchanged_on_disk() {
    let home = tempfile::tempdir().unwrap();
    let settings = CatalogConfig::default();
    seed(home.path(), &settings, 0, "remote").await;
    let user = json!({"providers":{"openai-codex":{"baseUrl":"http://localhost:32123/codex",
        "models":[{"id":"remote","name":"User title"},
                  {"id":"gpt-5.5","maxTokens":4096}]}}});
    let directory = home.path().join(".config/sparrow");
    tokio::fs::create_dir_all(&directory).await.unwrap();
    let bytes = serde_json::to_vec_pretty(&user).unwrap();
    tokio::fs::write(directory.join("models.json"), &bytes)
        .await
        .unwrap();
    let (_, models) = super::super::config::load(home.path()).await.unwrap();
    assert_eq!(
        models.providers[auth::PROVIDER].base_url,
        "http://localhost:32123/codex"
    );
    let model = models.find(auth::PROVIDER, "remote").unwrap();
    assert_eq!(model.name, "User title");
    assert_eq!(model.max_tokens, 128000);
    assert_eq!(
        models.find(auth::PROVIDER, "gpt-5.5").unwrap().max_tokens,
        4096
    );
    assert_eq!(models.overrides, user);
    assert_eq!(
        tokio::fs::read(directory.join("models.json"))
            .await
            .unwrap(),
        bytes
    );
    let duplicate =
        json!({"providers":{"openai-codex":{"models":[{"id":"remote"},{"id":"remote"}]}}});
    assert!(compose(home.path(), &settings, &duplicate).await.is_err());
    let invalid = json!({"providers":{"openai-codex":{"compat":{"supportsFinishReason":false}}}});
    assert!(
        super::super::config::catalog_models(home.path(), &settings, &invalid)
            .await
            .is_err()
    );
}
#[tokio::test]
async fn user_thinking_level_map_replaces_the_catalog_map_instead_of_merging_into_it() {
    let home = tempfile::tempdir().unwrap();
    let settings = CatalogConfig::default();
    let user = json!({"providers":{"openai-codex":{"models":[
        {"id":"gpt-5.5","thinkingLevelMap":{"xhigh":"xhigh"}}]}}});
    let models = compose(home.path(), &settings, &user).await.unwrap();
    let model = models.find(auth::PROVIDER, "gpt-5.5").unwrap();
    // The bundled map maps "minimal" to "low"; it must not survive the override.
    assert_eq!(model.levels(), ["xhigh"]);
    assert_eq!(model.effort("minimal"), "minimal");
    // Models without a user map keep the bundled one.
    assert_eq!(
        models
            .find(auth::PROVIDER, "gpt-5.6-luna")
            .unwrap()
            .effort("minimal"),
        "low"
    );
    // An explicitly empty map clears the bundled levels instead of keeping them.
    let user = json!({"providers":{"openai-codex":{"models":[
        {"id":"gpt-5.5","thinkingLevelMap":{}}]}}});
    let models = compose(home.path(), &settings, &user).await.unwrap();
    let model = models.find(auth::PROVIDER, "gpt-5.5").unwrap();
    assert_eq!(
        model.levels(),
        ["off", "minimal", "low", "medium", "high", "xhigh", "max"]
    );
}
#[tokio::test]
async fn concurrent_forced_refreshes_share_one_request_and_can_be_cancelled_independently() {
    let home = Arc::new(tempfile::tempdir().unwrap());
    let seen = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let count = Arc::new(AtomicU64::new(0));
    let (observed, unblock, requests) = (seen.clone(), release.clone(), count.clone());
    let router = Router::new().route(
        "/api/models/providers/openai-codex",
        get(move || {
            let (seen, release, count) = (observed.clone(), unblock.clone(), requests.clone());
            async move {
                count.fetch_add(1, Ordering::SeqCst);
                seen.notify_one();
                release.notified().await;
                Json(json!([wire("remote")]))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let settings = CatalogConfig {
        enabled: true,
        base_url: format!("http://{}", listener.local_addr().unwrap()),
    };
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let catalog = Arc::new(Catalog::new(true).unwrap());
    let cancel = CancellationToken::new();
    let first = {
        let (home, catalog, settings, cancel) = (
            home.clone(),
            catalog.clone(),
            settings.clone(),
            cancel.clone(),
        );
        tokio::spawn(async move { catalog.refresh(home.path(), &settings, true, &cancel).await })
    };
    seen.notified().await;
    let second_ready = Arc::new(tokio::sync::Notify::new());
    let second = {
        let (home, catalog, settings, ready) = (
            home.clone(),
            catalog.clone(),
            settings.clone(),
            second_ready.clone(),
        );
        tokio::spawn(async move {
            ready.notify_one();
            catalog
                .refresh(home.path(), &settings, true, &CancellationToken::new())
                .await
        })
    };
    second_ready.notified().await;
    release.notify_one();
    assert!(first.await.unwrap().unwrap());
    assert!(second.await.unwrap().unwrap());
    assert_eq!(count.load(Ordering::SeqCst), 1);
    cancel.cancel();
    assert!(
        catalog
            .refresh(home.path(), &settings, true, &cancel)
            .await
            .is_err()
    );
    assert_eq!(count.load(Ordering::SeqCst), 1);
    server.abort();
}
#[tokio::test]
async fn legacy_provider_compat_is_rejected_without_rewriting_user_data() {
    let home = tempfile::tempdir().unwrap();
    let settings = CatalogConfig::default();
    seed(home.path(), &settings, 0, "remote").await;
    let user = json!({"providers":{"openai-codex":{"compat":{"supportsOpenAIGrammarTools":false},
        "models":[{"id":"gpt-5.5","compat":{"supportsOpenAIGrammarTools":true}}]}}});
    assert!(
        super::super::config::catalog_models(home.path(), &settings, &user)
            .await
            .is_err()
    );
}
#[tokio::test]
async fn oversized_responses_invalid_capabilities_and_unsafe_sources_are_rejected() {
    let home = tempfile::tempdir().unwrap();
    let mock = mock(vec![(
        StatusCode::OK,
        json!({"extra":"x".repeat(MAX_BYTES)}),
        None,
    )])
    .await;
    seed(home.path(), &mock.settings, 0, "cached").await;
    let before = tokio::fs::read(cache_path(home.path())).await.unwrap();
    assert!(
        Catalog::new(true)
            .unwrap()
            .refresh(home.path(), &mock.settings, true, &CancellationToken::new())
            .await
            .is_err()
    );
    assert_eq!(
        tokio::fs::read(cache_path(home.path())).await.unwrap(),
        before
    );
    for (field, value) in [
        ("thinkingLevelMap", json!({"high":"unsupported"})),
        (
            "inputLimits",
            json!({"images":{"resize":{"jpegQuality":101}}}),
        ),
    ] {
        let mut model = wire("invalid");
        model[field] = value;
        assert!(parse(json!([model])).is_err());
    }
    for base_url in [
        "file:///etc/passwd",
        "https://user:password@pi.dev",
        "https://pi.dev?token=private",
        "https://pi.dev#fragment",
    ] {
        assert!(
            endpoint(&CatalogConfig {
                enabled: true,
                base_url: base_url.into()
            })
            .is_err()
        );
    }
}
#[tokio::test]
async fn timeout_does_not_delete_cache_or_leave_a_refresh_lock_held() {
    let home = tempfile::tempdir().unwrap();
    let router = Router::new().route(
        "/api/models/providers/openai-codex",
        get(|| async {
            tokio::time::sleep(Duration::from_secs(10)).await;
            Json(json!([]))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let settings = CatalogConfig {
        enabled: true,
        base_url: format!("http://{}", listener.local_addr().unwrap()),
    };
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    seed(home.path(), &settings, 0, "cached").await;
    let mut catalog = Catalog::new(true).unwrap();
    catalog.client = reqwest::Client::builder()
        .timeout(Duration::from_millis(30))
        .build()
        .unwrap();
    let cancel = CancellationToken::new();
    for _ in 0..2 {
        assert!(
            catalog
                .refresh(home.path(), &settings, true, &cancel)
                .await
                .is_err()
        );
    }
    assert!(
        cached(home.path(), endpoint(&settings).unwrap().as_str())
            .await
            .is_some()
    );
    server.abort();
}
