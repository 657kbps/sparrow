use super::*;
use crate::core::{
    auth,
    model_catalog::{Catalog, cache_path},
};
use axum::{Json, Router, http::HeaderMap, routing::get};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use std::sync::atomic::AtomicUsize;

fn wire(id: &str) -> Value {
    json!({"id":id,"name":id,"reasoning":true,"contextWindow":200000,"maxTokens":4096,"input":["text"],"thinkingLevelMap":{"minimal":"low","xhigh":"xhigh"}})
}
struct Mock {
    settings: config::CatalogConfig,
    body: Arc<Mutex<Value>>,
    seen: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
    count: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Mock {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn mock(block_first: bool) -> Mock {
    let body = Arc::new(Mutex::new(json!([wire("remote")])));
    let seen = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let count = Arc::new(AtomicUsize::new(0));
    let blocked = Arc::new(AtomicBool::new(block_first));
    let (response, requested, unblock, attempts) =
        (body.clone(), seen.clone(), release.clone(), count.clone());
    let router = Router::new().route(
        "/api/models/providers/openai-codex",
        get(move |headers: HeaderMap| {
            let (body, seen, release, count, blocked) = (
                response.clone(),
                requested.clone(),
                unblock.clone(),
                attempts.clone(),
                blocked.clone(),
            );
            async move {
                assert!(headers.get("authorization").is_none());
                assert!(headers.get("chatgpt-account-id").is_none());
                count.fetch_add(1, Ordering::SeqCst);
                seen.notify_one();
                if blocked.swap(false, Ordering::SeqCst) {
                    release.notified().await;
                }
                Json(body.lock().await.clone())
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let settings = config::CatalogConfig {
        enabled: true,
        base_url: format!("http://{}", listener.local_addr().unwrap()),
    };
    Mock {
        settings,
        body,
        seen,
        release,
        count,
        task: tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        }),
    }
}
async fn home(settings: &config::CatalogConfig) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    config::load(home.path()).await.unwrap();
    let directory = home.path().join(".config/sparrow");
    tokio::fs::write(
        directory.join("config.json"),
        serde_json::to_vec(
            &json!({"defaultProvider":"local","defaultModel":"local","modelCatalog":settings}),
        )
        .unwrap(),
    )
    .await
    .unwrap();
    tokio::fs::write(directory.join("models.json"),serde_json::to_vec(&json!({"providers":{"local":{"api":"openai-completions","baseUrl":"http://127.0.0.1:1","models":[{"id":"local","name":"Local model","reasoning":false,"contextWindow":100000,"maxTokens":4096}]}}})).unwrap()).await.unwrap();
    home
}
async fn wait_model(service: &Service, id: &str) {
    let mut changes = service.subscribe();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if service
                .shared
                .data
                .lock()
                .await
                .as_ref()
                .unwrap()
                .models
                .find(auth::PROVIDER, id)
                .is_some()
            {
                break;
            }
            changes.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
}
async fn login(home: &Path) {
    let access = format!(
        "header.{}.signature",
        URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(
                &json!({"https://api.openai.com/auth":{"chatgpt_account_id":"account"}})
            )
            .unwrap()
        )
    );
    tokio::fs::write(auth::path(home),serde_json::to_vec(&json!({"access_token":access,"refresh_token":"refresh-private","expires_at":0,"account_id":"account"})).unwrap()).await.unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(auth::path(home), std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}
#[tokio::test]
async fn startup_is_nonblocking_login_enables_codex_and_catalog_never_changes_current_selection() {
    let mock = mock(true).await;
    let home = home(&mock.settings).await;
    let user_path = home.path().join(".config/sparrow/models.json");
    let user_bytes = tokio::fs::read(&user_path).await.unwrap();
    let service = Service::with_catalog(
        home.path().into(),
        home.path().into(),
        Catalog::new(true).unwrap(),
    )
    .unwrap();
    tokio::time::timeout(
        Duration::from_secs(2),
        service.call("agent.initialize", json!({})),
    )
    .await
    .unwrap()
    .unwrap();
    mock.seen.notified().await;
    let before = service.state().await.unwrap();
    assert_eq!(before.model_name, "Local model");
    service.call("model.cycle", json!({})).await.unwrap();
    assert_eq!(service.state().await.unwrap().model_name, "Local model");
    let mut settings = service.subscribe_settings();
    mock.release.notify_one();
    wait_model(&service, "remote").await;
    assert!(
        settings.has_changed().unwrap(),
        "idle catalog updates notify selector subscribers"
    );
    settings.borrow_and_update();
    assert!(
        service
            .settings()
            .await
            .unwrap()
            .models
            .iter()
            .all(|model| model.provider != auth::PROVIDER)
    );
    let after = service.state().await.unwrap();
    assert_eq!(after.model_name, before.model_name);
    assert_eq!(after.session_id, before.session_id);
    assert_eq!(after.items, before.items);
    assert_eq!(tokio::fs::read(&user_path).await.unwrap(), user_bytes);
    login(home.path()).await;
    service.authentication_changed();
    assert!(
        settings.has_changed().unwrap(),
        "login changes model availability without a prompt"
    );
    assert!(
        service
            .settings()
            .await
            .unwrap()
            .models
            .iter()
            .any(|model| model.id == "openai-codex/remote")
    );
    service.call("model.cycle", json!({})).await.unwrap();
    assert_eq!(
        service
            .shared
            .data
            .lock()
            .await
            .as_ref()
            .unwrap()
            .selection
            .provider,
        auth::PROVIDER
    );
    assert!(cache_path(home.path()).exists());
    service.close().await.unwrap();
}
#[tokio::test]
async fn explicit_reload_refreshes_models_and_preserves_user_metadata_and_history() {
    let mock = mock(false).await;
    let home = home(&mock.settings).await;
    let user_path = home.path().join(".config/sparrow/models.json");
    let mut user: Value =
        serde_json::from_slice(&tokio::fs::read(&user_path).await.unwrap()).unwrap();
    user["providers"][auth::PROVIDER] =
        json!({"models":[{"id":"gpt-5.5","name":"Custom Codex title"}]});
    let user_bytes = serde_json::to_vec(&user).unwrap();
    tokio::fs::write(&user_path, &user_bytes).await.unwrap();
    let service = Service::with_catalog(
        home.path().into(),
        home.path().into(),
        Catalog::new(true).unwrap(),
    )
    .unwrap();
    service.call("agent.initialize", json!({})).await.unwrap();
    wait_model(&service, "remote").await;
    let before = service.state().await.unwrap();
    *mock.body.lock().await = json!([wire("fresh")]);
    service.call("agent.reload", json!({})).await.unwrap();
    let after = service.state().await.unwrap();
    assert_eq!(after.session_id, before.session_id);
    assert_eq!(after.items, before.items);
    assert_eq!(after.model_name, "Local model");
    let data = service.shared.data.lock().await;
    let models = &data.as_ref().unwrap().models;
    assert!(models.find(auth::PROVIDER, "fresh").is_some());
    assert_eq!(
        models.find(auth::PROVIDER, "gpt-5.5").unwrap().name,
        "Custom Codex title"
    );
    drop(data);
    assert_eq!(tokio::fs::read(&user_path).await.unwrap(), user_bytes);
    assert_eq!(mock.count.load(Ordering::SeqCst), 2);
    service.close().await.unwrap();
}
#[tokio::test]
async fn metadata_refresh_does_not_implicitly_apply_unsaved_config_reload_or_revert_live_selection()
{
    let mock = mock(true).await;
    let home = home(&mock.settings).await;
    let service = Service::with_catalog(
        home.path().into(),
        home.path().into(),
        Catalog::new(true).unwrap(),
    )
    .unwrap();
    service.call("agent.initialize", json!({})).await.unwrap();
    mock.seen.notified().await;
    let user_path = home.path().join(".config/sparrow/models.json");
    let mut user: Value =
        serde_json::from_slice(&tokio::fs::read(&user_path).await.unwrap()).unwrap();
    user["providers"]["local"]["models"][0]["name"] = json!("Needs explicit reload");
    tokio::fs::write(&user_path, serde_json::to_vec(&user).unwrap())
        .await
        .unwrap();
    login(home.path()).await;
    service.authentication_changed();
    service.call("model.cycle", json!({})).await.unwrap();
    service.call("model.cycle", json!({})).await.unwrap();
    let selected = service.state().await.unwrap().model_name;
    mock.release.notify_one();
    wait_model(&service, "remote").await;
    assert_eq!(service.state().await.unwrap().model_name, selected);
    assert_eq!(
        service
            .shared
            .data
            .lock()
            .await
            .as_ref()
            .unwrap()
            .models
            .find("local", "local")
            .unwrap()
            .name,
        "Local model"
    );
    service.call("agent.reload", json!({})).await.unwrap();
    assert_eq!(service.state().await.unwrap().model_name, selected);
    assert_eq!(
        service
            .shared
            .data
            .lock()
            .await
            .as_ref()
            .unwrap()
            .models
            .find("local", "local")
            .unwrap()
            .name,
        "Needs explicit reload"
    );
    service.close().await.unwrap();
}
#[tokio::test]
async fn close_cancels_background_catalog_without_waiting_for_network_or_publishing_after_shutdown()
{
    let mock = mock(true).await;
    let home = home(&mock.settings).await;
    let service = Service::with_catalog(
        home.path().into(),
        home.path().into(),
        Catalog::new(true).unwrap(),
    )
    .unwrap();
    service.call("agent.initialize", json!({})).await.unwrap();
    mock.seen.notified().await;
    tokio::time::timeout(Duration::from_secs(1), service.close())
        .await
        .unwrap()
        .unwrap();
    mock.release.notify_one();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(!cache_path(home.path()).exists());
    assert!(service.shared.models_catalog_task.lock().unwrap().is_none());
}
#[tokio::test]
async fn disabled_catalog_makes_no_requests_and_failed_reload_refresh_keeps_local_models() {
    let mock = mock(false).await;
    let mut settings = mock.settings.clone();
    settings.enabled = false;
    let home = home(&settings).await;
    let service = Service::with_catalog(
        home.path().into(),
        home.path().into(),
        Catalog::new(true).unwrap(),
    )
    .unwrap();
    service.call("agent.initialize", json!({})).await.unwrap();
    service.call("agent.reload", json!({})).await.unwrap();
    assert_eq!(mock.count.load(Ordering::SeqCst), 0);
    settings.enabled = true;
    tokio::fs::write(
        home.path().join(".config/sparrow/config.json"),
        serde_json::to_vec(
            &json!({"defaultProvider":"local","defaultModel":"local","modelCatalog":settings}),
        )
        .unwrap(),
    )
    .await
    .unwrap();
    service.call("agent.reload", json!({})).await.unwrap();
    wait_model(&service, "remote").await;
    let before = service.state().await.unwrap();
    let bytes = tokio::fs::read(cache_path(home.path())).await.unwrap();
    *mock.body.lock().await = json!([{"id":"invalid"}]);
    service.call("agent.reload", json!({})).await.unwrap();
    assert_eq!(
        tokio::fs::read(cache_path(home.path())).await.unwrap(),
        bytes
    );
    let after = service.state().await.unwrap();
    assert_eq!(after.model_name, before.model_name);
    assert_eq!(after.items, before.items);
    assert!(
        service
            .shared
            .data
            .lock()
            .await
            .as_ref()
            .unwrap()
            .models
            .find(auth::PROVIDER, "remote")
            .is_some()
    );
    service.close().await.unwrap();
}
#[tokio::test]
async fn empty_authenticated_choice_set_returns_a_useful_error_and_invalid_auth_stays_hidden() {
    let home = tempfile::tempdir().unwrap();
    config::load(home.path()).await.unwrap();
    tokio::fs::write(
        home.path().join(".config/sparrow/models.json"),
        br#"{"providers":{}}"#,
    )
    .await
    .unwrap();
    let service = Service::new(home.path().into(), home.path().into()).unwrap();
    service.call("agent.initialize", json!({})).await.unwrap();
    assert!(
        service
            .call("model.cycle", json!({}))
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("/login")
    );
    tokio::fs::write(
        auth::path(home.path()),
        br#"{"openai-codex":{"type":"oauth","access":"bad","refresh":"bad"}}"#,
    )
    .await
    .unwrap();
    assert!(service.call("model.cycle", json!({})).await.is_err());
    login(home.path()).await;
    service.authentication_changed();
    assert!(service.call("model.cycle", json!({})).await.is_ok());
    service.close().await.unwrap();
}
