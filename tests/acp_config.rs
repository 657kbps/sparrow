//! Model discovery and selection through the standard path used by ACP clients.
mod common;
use common::Core;
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};
use tokio::sync::{Mutex, Notify};

fn model(id: &str, reasoning: bool) -> Value {
    json!({"id":id,"name":id,"reasoning":reasoning,"contextWindow":100000,"maxTokens":4096})
}
fn configure(home: &Path, base: &str) -> Value {
    let directory = home.join(".config/sparrow");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("config.json"),
        serde_json::to_vec(&json!({
            "defaultProvider":"a","defaultModel":"plain","enabledModels":["a/*","b/**","locked/*"],
            "modelCatalog":{"enabled":false},"compaction":{"enabled":false}
        }))
        .unwrap(),
    )
    .unwrap();
    let mut reasoning = model("reason", true);
    reasoning["thinkingLevelMap"] = json!({"off":"off","low":"low","high":"high","max":null});
    let catalog = json!({"providers":{
        "a":{"api":"openai-completions","baseUrl":base,"models":[model("plain",false),reasoning]},
        "b":{"api":"openai-completions","baseUrl":base,"models":[model("plain",false),model("org/nested",false)]},
        "locked":{"api":"openai-completions","baseUrl":base,"apiKey":"$SPARROW_ACP_TEST_NO_CREDENTIAL","models":[model("private",false)]}
    }});
    save_models(home, &catalog);
    catalog
}
fn save_models(home: &Path, catalog: &Value) {
    std::fs::write(
        home.join(".config/sparrow/models.json"),
        serde_json::to_vec(catalog).unwrap(),
    )
    .unwrap();
}
fn option<'a>(response: &'a Value, category: &str) -> &'a Value {
    response["configOptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|option| option["category"] == category)
        .unwrap()
}
fn values(option: &Value) -> Vec<&str> {
    option["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value["value"].as_str().unwrap())
        .collect()
}
fn latest_update<'a>(core: &'a Core, id: &str) -> &'a Value {
    &core
        .events
        .iter()
        .rev()
        .find(|event| {
            event["method"] == "session/update"
                && event["params"]["sessionId"] == id
                && event["params"]["update"]["sessionUpdate"] == "config_option_update"
        })
        .expect("a standard selector update must be sent before the response")["params"]["update"]
}
async fn set(core: &mut Core, id: &str, config: &str, value: &str) -> Value {
    core.call(
        "session/set_config_option",
        json!({"sessionId":id,"configId":config,"value":value}),
    )
    .await
}
#[tokio::test]
async fn custom_thinking_labels_follow_the_selected_model_in_responses_and_updates() {
    let home = tempfile::tempdir().unwrap();
    configure(home.path(), "http://127.0.0.1:1");
    let directory = home.path().join(".config/sparrow");
    std::fs::write(
        directory.join("config.json"),
        serde_json::to_vec(&json!({
            "defaultProvider":"xiaomi","defaultModel":"mimo-v2.6-pro",
            "enabledModels":["xiaomi/*","cpa/*","deepseek/*"],
            "modelCatalog":{"enabled":false}
        }))
        .unwrap(),
    )
    .unwrap();
    let mut gemini = model("gemini-3.8-flash-high", true);
    gemini["thinkingLevelMap"] = json!({"High":"high"});
    let mut mimo = model("mimo-v2.6-pro", true);
    mimo["thinkingLevelMap"] = json!({"Thinking off":"off","Thinking on":"high"});
    let mut deepseek = model("deepseek-flash", true);
    deepseek["thinkingLevelMap"] = json!({"High":"high","Max":"max"});
    save_models(
        home.path(),
        &json!({"providers":{
            "cpa":{"rigProvider":"openai","api":"openai-completions","baseUrl":"http://127.0.0.1:1","models":[gemini]},
            "xiaomi":{"rigProvider":"xiaomimimo","api":"openai-completions","baseUrl":"http://127.0.0.1:1","models":[mimo]},
            "deepseek":{"rigProvider":"deepseek","api":"openai-completions","baseUrl":"http://127.0.0.1:1","models":[deepseek]}
        }}),
    );
    let mut core = Core::start(home.path()).await;
    let created = core
        .call("session/new", json!({"cwd":home.path(),"mcpServers":[]}))
        .await;
    let id = created["sessionId"].as_str().unwrap();
    assert_eq!(
        values(option(&created, "thought_level")),
        ["Thinking off", "Thinking on"]
    );
    for (model, expected) in [
        ("cpa/gemini-3.8-flash-high", vec!["High"]),
        ("deepseek/deepseek-flash", vec!["High", "Max"]),
        ("xiaomi/mimo-v2.6-pro", vec!["Thinking off", "Thinking on"]),
    ] {
        let selected = set(&mut core, id, "model", model).await;
        assert_eq!(option(&selected, "model")["currentValue"], model);
        assert_eq!(
            values(option(&selected, "thought_level")),
            expected,
            "{model}"
        );
        assert_eq!(
            values(option(latest_update(&core, id), "thought_level")),
            expected,
            "{model} update"
        );
    }
    core.stop().await;
}

#[tokio::test]
async fn new_session_exposes_model_catalog_and_strict_model_dependent_thinking_levels() {
    let home = tempfile::tempdir().unwrap();
    configure(home.path(), "http://127.0.0.1:1");
    let mut core = Core::start(home.path()).await;
    let created = core
        .call("session/new", json!({"cwd":home.path(),"mcpServers":[]}))
        .await;
    let id = created["sessionId"].as_str().unwrap();
    // Like Paseo, read only standard configOptions, without Sparrow metadata.
    let models = option(&created, "model");
    assert_eq!(models["type"], "select");
    assert_eq!(models["currentValue"], "a/plain");
    assert_eq!(
        values(models),
        ["a/plain", "a/reason", "b/plain", "b/org/nested"]
    );
    assert_eq!(values(option(&created, "thought_level")), ["off"]);
    let selected = set(&mut core, id, "model", "a/reason").await;
    assert_eq!(option(&selected, "model")["currentValue"], "a/reason");
    assert_eq!(
        values(option(&selected, "thought_level")),
        ["off", "low", "high"]
    );
    assert_eq!(
        latest_update(&core, id)["configOptions"],
        selected["configOptions"]
    );
    let thinking = set(&mut core, id, "thought_level", "high").await;
    assert_eq!(option(&thinking, "thought_level")["currentValue"], "high");
    let same = set(&mut core, id, "model", "a/reason").await;
    assert_eq!(
        same, thinking,
        "selecting the current model must not reset thinking"
    );
    let nested = set(&mut core, id, "model", "b/org/nested").await;
    assert_eq!(option(&nested, "model")["currentValue"], "b/org/nested");
    assert_eq!(values(option(&nested, "thought_level")), ["off"]);
    assert_eq!(option(&nested, "thought_level")["currentValue"], "off");
    core.stop().await;
}
#[tokio::test]
async fn invalid_selectors_are_invalid_params_and_leave_configuration_unchanged() {
    let home = tempfile::tempdir().unwrap();
    configure(home.path(), "http://127.0.0.1:1");
    let mut core = Core::start(home.path()).await;
    let id = core.new_session(home.path()).await;
    for (config, value) in [
        ("unknown", json!("off")),
        ("model", json!("plain")),
        ("model", json!("a/missing")),
        ("model", json!("locked/private")),
        ("model", json!("")),
        ("model", json!(true)),
        ("thought_level", json!("high")),
        ("thought_level", json!("invalid")),
    ] {
        let request = core
            .request(
                "session/set_config_option",
                json!({"sessionId":id,"configId":config,"value":value}),
            )
            .await;
        let response = core.response(request).await;
        assert_eq!(response["error"]["code"], -32602, "{response}");
    }
    let session = core
        .call(
            "session/resume",
            json!({"sessionId":id,"cwd":home.path(),"mcpServers":[]}),
        )
        .await;
    assert_eq!(option(&session, "model")["currentValue"], "a/plain");
    assert_eq!(option(&session, "thought_level")["currentValue"], "off");
    set(&mut core, &id, "model", "a/reason").await;
    let request = core
        .request(
            "session/set_config_option",
            json!({"sessionId":id,"configId":"thought_level","value":"max"}),
        )
        .await;
    assert_eq!(core.response(request).await["error"]["code"], -32602);
    core.call("session/close", json!({"sessionId":id})).await;
    let request = core
        .request(
            "session/set_config_option",
            json!({"sessionId":id,"configId":"model","value":"a/plain"}),
        )
        .await;
    assert_eq!(core.response(request).await["error"]["code"], -32602);
    core.stop().await;
}
#[tokio::test]
async fn selection_is_session_local_and_restored_by_load_and_resume_before_any_prompt() {
    let home = tempfile::tempdir().unwrap();
    configure(home.path(), "http://127.0.0.1:1");
    let mut core = Core::start(home.path()).await;
    let first = core.new_session(home.path()).await;
    let second = core.new_session(home.path()).await;
    set(&mut core, &first, "model", "a/reason").await;
    let selected = set(&mut core, &first, "thought_level", "high").await;
    let other = core
        .call(
            "session/resume",
            json!({"sessionId":second,"cwd":home.path(),"mcpServers":[]}),
        )
        .await;
    assert_eq!(option(&other, "model")["currentValue"], "a/plain");
    assert_eq!(option(&other, "thought_level")["currentValue"], "off");
    core.stop().await;
    let mut core = Core::start(home.path()).await;
    let loaded = core
        .call(
            "session/load",
            json!({"sessionId":first,"cwd":home.path(),"mcpServers":[]}),
        )
        .await;
    assert_eq!(loaded["configOptions"], selected["configOptions"]);
    core.call("session/close", json!({"sessionId":first})).await;
    let resumed = core
        .call(
            "session/resume",
            json!({"sessionId":first,"cwd":home.path(),"mcpServers":[]}),
        )
        .await;
    assert_eq!(resumed["configOptions"], selected["configOptions"]);
    core.stop().await;
}
#[tokio::test]
async fn reload_and_cycle_publish_complete_updated_selectors() {
    let home = tempfile::tempdir().unwrap();
    let mut catalog = configure(home.path(), "http://127.0.0.1:1");
    let mut core = Core::start(home.path()).await;
    let id = core.new_session(home.path()).await;
    core.extension(&id, json!({"type":"cycle_model"})).await;
    assert_eq!(
        option(latest_update(&core, &id), "model")["currentValue"],
        "a/reason"
    );
    core.extension(&id, json!({"type":"cycle_thinking"})).await;
    assert_eq!(
        option(latest_update(&core, &id), "thought_level")["currentValue"],
        "low"
    );
    catalog["providers"]["a"]["models"][1]["name"] = json!("Renamed reasoning model");
    catalog["providers"]["a"]["models"][1]["thinkingLevelMap"] = json!({"off":"off","high":"high"});
    save_models(home.path(), &catalog);
    core.extension(&id, json!({"type":"reload"})).await;
    let update = latest_update(&core, &id);
    assert_eq!(values(option(update, "thought_level")), ["off", "high"]);
    assert_eq!(option(update, "thought_level")["currentValue"], "off");
    assert_eq!(
        option(update, "model")["options"][1]["name"],
        "Renamed reasoning model"
    );
    catalog["providers"]["a"]["models"] = json!([model("plain", false)]);
    save_models(home.path(), &catalog);
    core.extension(&id, json!({"type":"reload"})).await;
    let update = latest_update(&core, &id);
    assert_eq!(option(update, "model")["currentValue"], "a/plain");
    assert!(!values(option(update, "model")).contains(&"a/reason"));
    assert_eq!(values(option(update, "thought_level")), ["off"]);
    core.stop().await;
}

#[tokio::test]
async fn changing_configuration_during_a_turn_only_affects_the_next_turn() {
    let home = tempfile::tempdir().unwrap();
    let seen = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    let (seen_handler, release_handler, bodies) = (seen.clone(), release.clone(), requests.clone());
    let app = axum::Router::new().route("/chat/completions", axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
        let (seen, release, bodies) = (seen_handler.clone(), release_handler.clone(), bodies.clone());
        async move {
            bodies.lock().await.push(body);
            seen.notify_one();
            release.notified().await;
            let response = json!({"choices":[{"index":0,"delta":{"role":"assistant","content":"done"},"finish_reason":"stop"}]});
            ([("content-type","text/event-stream")], format!("data: {response}\n\ndata: [DONE]\n\n"))
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    configure(
        home.path(),
        &format!("http://{}", listener.local_addr().unwrap()),
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let mut core = Core::start(home.path()).await;
    let id = core.new_session(home.path()).await;
    let first = core
        .request(
            "session/prompt",
            json!({"sessionId":id,"prompt":[{"type":"text","text":"first"}]}),
        )
        .await;
    tokio::time::timeout(std::time::Duration::from_secs(4), seen.notified())
        .await
        .unwrap();
    set(&mut core, &id, "model", "a/reason").await;
    set(&mut core, &id, "thought_level", "high").await;
    assert_eq!(
        requests.lock().await.len(),
        1,
        "configuration does not restart the active turn"
    );
    release.notify_one();
    assert_eq!(
        core.response(first).await["result"]["stopReason"],
        "end_turn"
    );
    let second = core
        .request(
            "session/prompt",
            json!({"sessionId":id,"prompt":[{"type":"text","text":"second"}]}),
        )
        .await;
    tokio::time::timeout(std::time::Duration::from_secs(4), seen.notified())
        .await
        .unwrap();
    {
        let bodies = requests.lock().await;
        assert_eq!(bodies[0]["model"], "plain");
        assert_eq!(bodies[1]["model"], "reason");
        assert_eq!(bodies[1]["reasoning_effort"], "high");
    }
    release.notify_one();
    assert_eq!(
        core.response(second).await["result"]["stopReason"],
        "end_turn"
    );
    core.stop().await;
    server.abort();
}

#[tokio::test]
async fn idle_catalog_refresh_sends_config_option_update_without_another_request() {
    let home = tempfile::tempdir().unwrap();
    configure(home.path(), "http://127.0.0.1:1");
    let directory = home.path().join(".config/sparrow");
    std::fs::write(
        directory.join("chatgpt-auth.json"),
        serde_json::to_vec(&json!({
            "access_token":"acp-catalog-test-token","refresh_token":"acp-catalog-test-refresh",
            "account_id":"account","expires_at":0
        }))
        .unwrap(),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            directory.join("chatgpt-auth.json"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }
    let release = Arc::new(Notify::new());
    let gate = release.clone();
    let app = axum::Router::new().route(
        "/api/models/providers/openai-codex",
        axum::routing::get(move |headers: axum::http::HeaderMap| {
            let gate = gate.clone();
            async move {
                assert!(headers.get("authorization").is_none());
                assert!(headers.get("chatgpt-account-id").is_none());
                gate.notified().await;
                axum::Json(json!([model("remote-acp", true)]))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::fs::write(
        directory.join("config.json"),
        serde_json::to_vec(&json!({
            "defaultProvider":"a","defaultModel":"plain","enabledModels":["a/*","openai-codex/*"],
            "modelCatalog":{"enabled":true,"baseUrl":base}
        }))
        .unwrap(),
    )
    .unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let mut core = Core::start(home.path()).await;
    let created = core
        .call("session/new", json!({"cwd":home.path(),"mcpServers":[]}))
        .await;
    let id = created["sessionId"].as_str().unwrap();
    assert!(!values(option(&created, "model")).contains(&"openai-codex/remote-acp"));
    release.notify_one();
    loop {
        let event = core.read().await;
        assert_eq!(event["method"], "session/update");
        let update = &event["params"]["update"];
        if update["sessionUpdate"] == "config_option_update"
            && values(option(update, "model")).contains(&"openai-codex/remote-acp")
        {
            assert_eq!(event["params"]["sessionId"], id);
            assert_eq!(option(update, "model")["currentValue"], "a/plain");
            break;
        }
        core.events.push(event);
    }
    core.stop().await;
    server.abort();
}
