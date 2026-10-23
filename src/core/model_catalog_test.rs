use super::*;

fn wire(id: &str) -> Value {
    json!({"id":id,"name":id,"provider":"openai-codex","api":"openai-codex-responses","reasoning":true,
        "contextWindow":272000,"maxTokens":128000,"input":["text","image"],
        "thinkingLevelMap":{"off":null,"minimal":"Minimal Thinking","xhigh":"Extra High"},
        "compat":{"supportsOpenAIGrammarTools":true,"futureCapability":true},
        "inputLimits":{"maxRequestBytes":100,"images":{"maxPerRequest":5,"resize":{"maxWidth":1000,"futureField":true}}}})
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
        assert_eq!(model.effort("minimal"), "minimal");
        assert_eq!(model.thinking_label("minimal"), "Minimal Thinking");
        assert_eq!(model.thinking_label("low"), "low");
        assert_eq!(model.thinking_label("xhigh"), "Extra High");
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
        ("thinkingLevelMap", json!({"unknown_key":"custom label"})),
        (
            "inputLimits",
            json!({"images":{"resize":{"jpegQuality":101}}}),
        ),
    ] {
        let mut model = wire("test");
        model[field] = value;
        assert!(parse(json!([model])).is_err());
    }
    // Rejects invalid canonical key, but allows any display label value
    let mut model = wire("test");
    model["thinkingLevelMap"] = json!({"high": "any custom display label"});
    assert!(parse(json!([model])).is_ok());

    let provider = builtin();
    assert_eq!(provider.api, API);
    assert!(provider.api_key.is_none());
    assert!(provider.models.len() > 1);
    assert!(
        provider
            .models
            .iter()
            .all(|model| model.remote_compaction.as_deref() == Some("codex-v2"))
    );
}
#[tokio::test]
async fn user_overrides_are_additive_take_priority_and_remain_unchanged_on_disk() {
    let home = tempfile::tempdir().unwrap();
    let user = json!({"providers":{"openai-codex":{"baseUrl":"http://localhost:32123/codex",
        "models":[{"id":"custom-codex","name":"User title","reasoning":true,"contextWindow":128000,"maxTokens":128000,"input":["text"]},
                  {"id":"gpt-5.5","name":"User title","maxTokens":4096}]}}});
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
    let custom = models.find(auth::PROVIDER, "custom-codex").unwrap();
    assert_eq!(custom.name, "User title");
    assert_eq!(custom.max_tokens, 128000);
    assert_eq!(custom.remote_compaction.as_deref(), Some("codex-v2"));
    let model = models.find(auth::PROVIDER, "gpt-5.5").unwrap();
    assert_eq!(model.name, "User title");
    assert_eq!(model.max_tokens, 4096);
    assert_eq!(model.remote_compaction.as_deref(), Some("codex-v2"));
    assert_eq!(models.overrides, user);
    assert_eq!(
        tokio::fs::read(directory.join("models.json"))
            .await
            .unwrap(),
        bytes
    );
    let duplicate =
        json!({"providers":{"openai-codex":{"models":[{"id":"gpt-5.5"},{"id":"gpt-5.5"}]}}});
    assert!(compose(&duplicate).is_err());
    let legacy = json!({"providers":{"openai-codex":{"compat":{"supportsFinishReason":false}}}});
    let models = super::super::config::catalog_models(home.path(), &legacy).unwrap();
    assert_eq!(models.overrides, legacy);
}
#[test]
fn codex_defaults_choose_remote_in_auto_mode_and_local_mode_overrides_them() {
    use super::super::{
        compaction::{self, Strategy},
        config::{CompactionConfig, CompactionMode, Selection},
    };
    let models = compose(&json!({"providers":{}})).unwrap();
    let provider = &models.providers[auth::PROVIDER];
    let mut config = CompactionConfig::default();
    for model in &provider.models {
        let selection = Selection {
            provider: auth::PROVIDER.into(),
            model: model.clone(),
            thinking: "off".into(),
        };
        assert_eq!(
            compaction::strategy(&config, &selection, provider).unwrap(),
            Strategy::Remote
        );
        config.mode = CompactionMode::Local;
        assert_eq!(
            compaction::strategy(&config, &selection, provider).unwrap(),
            Strategy::Local
        );
        config.mode = CompactionMode::Auto;
    }
}

#[test]
fn explicit_null_disables_remote_for_bundled_and_custom_codex_models() {
    use super::super::{
        compaction::{self, Strategy},
        config::{CompactionConfig, Selection},
    };
    let user = json!({"providers":{"openai-codex":{"models":[
        {"id":"gpt-5.5", "remoteCompaction":null},
        {"id":"custom", "name":"Custom", "reasoning":false, "contextWindow":128000, "maxTokens":4096, "remoteCompaction":null}
    ]}}});
    let models = compose(&user).unwrap();
    let provider = &models.providers[auth::PROVIDER];
    for id in ["gpt-5.5", "custom"] {
        let model = models.find(auth::PROVIDER, id).unwrap();
        assert!(model.remote_compaction.is_none());
        let selection = Selection {
            provider: auth::PROVIDER.into(),
            model: model.clone(),
            thinking: "off".into(),
        };
        assert_eq!(
            compaction::strategy(&CompactionConfig::default(), &selection, provider).unwrap(),
            Strategy::Local
        );
    }
    assert_eq!(models.overrides, user);
    assert_eq!(
        models
            .find(auth::PROVIDER, "gpt-5.6-luna")
            .unwrap()
            .remote_compaction
            .as_deref(),
        Some("codex-v2")
    );
}

#[test]
fn remote_defaults_do_not_apply_to_other_providers_or_a_replaced_codex_protocol() {
    let model = json!({"id":"custom", "name":"Custom", "reasoning":false, "contextWindow":128000, "maxTokens":4096});
    let user = json!({"providers":{"other":{"api":API, "baseUrl":"https://other.invalid", "models":[model.clone()]}}});
    assert!(
        compose(&user).unwrap().providers["other"].models[0]
            .remote_compaction
            .is_none()
    );
    let user = json!({"providers":{"openai-codex":{"api":"openai-responses", "baseUrl":"https://other.invalid", "models":[model]}}});
    assert!(
        compose(&user).unwrap().providers[auth::PROVIDER].models[0]
            .remote_compaction
            .is_none()
    );
}

#[test]
fn user_thinking_level_map_replaces_the_catalog_map_instead_of_merging_into_it() {
    let user = json!({"providers":{"openai-codex":{"models":[
        {"id":"gpt-5.5","thinkingLevelMap":{"xhigh":"Extra High"}}]}}});
    let models = compose(&user).unwrap();
    let model = models.find(auth::PROVIDER, "gpt-5.5").unwrap();
    // The bundled map disables "minimal" and maps "low" to "minimal"; it must not survive the override.
    assert_eq!(model.levels(), ["xhigh"]);
    assert_eq!(model.effort("xhigh"), "xhigh");
    assert_eq!(model.thinking_label("xhigh"), "Extra High");
    assert_eq!(model.effort("minimal"), "minimal");
    // Models without a user map keep the bundled one.
    let luna = models.find(auth::PROVIDER, "gpt-5.6-luna").unwrap();
    assert_eq!(luna.effort("low"), "low");
    assert_eq!(luna.thinking_label("low"), "minimal");
    // An explicitly empty map clears the bundled levels instead of keeping them.
    let user = json!({"providers":{"openai-codex":{"models":[
        {"id":"gpt-5.5","thinkingLevelMap":{}}]}}});
    let models = compose(&user).unwrap();
    let model = models.find(auth::PROVIDER, "gpt-5.5").unwrap();
    assert_eq!(
        model.levels(),
        ["off", "minimal", "low", "medium", "high", "xhigh", "max"]
    );
}
#[test]
fn legacy_provider_compat_is_ignored_and_preserved_in_overrides() {
    let home = tempfile::tempdir().unwrap();
    let user = json!({"providers":{"openai-codex":{"compat":{"supportsOpenAIGrammarTools":false},
        "models":[{"id":"gpt-5.5","compat":{"supportsOpenAIGrammarTools":true}}]}}});
    let models = super::super::config::catalog_models(home.path(), &user).unwrap();
    assert_eq!(models.overrides, user);
    assert_eq!(models.providers[auth::PROVIDER].api, API);
    assert!(models.find(auth::PROVIDER, "gpt-5.5").is_some());
}
