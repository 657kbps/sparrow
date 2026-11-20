//! Shared model choices and durable explicit selection for protocol clients.
use super::*;
use crate::core::settings::{InvalidSetting, ModelChoice, SessionSettings};

pub(super) fn model_choices(active: &Active) -> Result<Vec<Selection>> {
    let models = &active.models;
    let config = &active.config;
    let scoped = models.scoped_selections(config)?;
    let candidates = if scoped.is_empty() {
        models
            .providers
            .iter()
            .flat_map(|(provider, value)| {
                value
                    .models
                    .iter()
                    .map(move |model| models.select(config, provider, &model.id, None))
            })
            .collect::<Result<Vec<_>>>()?
    } else {
        scoped
    };
    let available: std::collections::BTreeSet<_> = models
        .providers
        .iter()
        .filter(|(_, provider)| super::super::auth::available(provider))
        .map(|(name, _)| name.as_str())
        .collect();
    Ok(candidates
        .into_iter()
        .filter(|selection| available.contains(selection.provider.as_str()))
        .collect())
}
fn model_id(selection: &Selection) -> String {
    // Escape only the provider boundary; model IDs may contain namespaces.
    let provider = selection.provider.replace('%', "%25").replace('/', "%2F");
    format!("{provider}/{}", selection.model.id)
}
fn selectable_models(active: &Active) -> Result<Vec<Selection>> {
    let mut choices = model_choices(active)?;
    let mut seen = std::collections::BTreeSet::new();
    choices.retain(|selection| seen.insert(model_id(selection)));
    // A restored/current model may be outside enabledModels or awaiting login.
    // Always keep currentValue among the advertised choices.
    if !choices
        .iter()
        .any(|selection| model_id(selection) == model_id(&active.selection))
    {
        choices.push(active.selection.clone());
    }
    Ok(choices)
}
impl Service {
    pub(crate) fn authentication_changed(&self) {
        self.settings_changed();
    }
    pub fn subscribe_settings(&self) -> watch::Receiver<u64> {
        self.shared.settings_changes.subscribe()
    }
    pub(super) fn settings_changed(&self) {
        mcp::changed(&self.shared.settings_changes);
        self.changed();
    }
    pub async fn settings(&self) -> Result<SessionSettings> {
        let data = self.shared.data.lock().await;
        let active = data.as_ref().context("Initialize the agent first")?;
        let thinking_levels = active.selection.model.levels();
        let thinking_labels = thinking_levels
            .iter()
            .map(|level| {
                (
                    level.clone(),
                    active.selection.model.thinking_label(level).to_owned(),
                )
            })
            .collect();
        Ok(SessionSettings {
            models: selectable_models(active)?
                .into_iter()
                .map(|selection| ModelChoice {
                    id: model_id(&selection),
                    name: selection.model.name,
                    provider: selection.provider,
                })
                .collect(),
            current_model: model_id(&active.selection),
            thinking_levels,
            thinking_labels,
            current_thinking: active.selection.thinking.clone(),
            permission_mode: active.permissions.mode,
        })
    }
    pub(super) async fn set_model(&self, id: &str) -> Result<()> {
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Initialize the agent first")?;
        ensure!(
            active.session.worktree_attempt.is_none(),
            "Wait for worktree creation to finish"
        );
        let selection = selectable_models(active)?
            .into_iter()
            .find(|selection| model_id(selection) == id)
            .ok_or(InvalidSetting("Unknown or unavailable model ID"))?;
        if model_id(&active.selection) == id {
            return self.save_selection(active, active.selection.clone()).await;
        }
        self.save_selection(active, selection).await
    }
    pub(super) async fn set_thinking(&self, level: &str) -> Result<()> {
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Initialize the agent first")?;
        ensure!(
            active.session.worktree_attempt.is_none(),
            "Wait for worktree creation to finish"
        );
        if !active
            .selection
            .model
            .levels()
            .iter()
            .any(|supported| supported == level)
        {
            return Err(InvalidSetting("Unsupported thinking level for the current model").into());
        }
        let mut selection = active.selection.clone();
        selection.thinking = level.to_owned();
        self.save_selection(active, selection).await
    }
    async fn save_selection(&self, active: &mut Active, selection: Selection) -> Result<()> {
        let changed = model_id(&active.selection) != model_id(&selection)
            || active.selection.thinking != selection.thinking;
        let previous = (
            active.session.provider.clone(),
            active.session.model.clone(),
            active.session.thinking_level.clone(),
        );
        active.session.select(&selection);
        // Also persist empty externally-created sessions, so close/load restores
        // the explicit selection even before the first prompt.
        if let Err(error) = active.store.save_created(&active.session).await {
            (
                active.session.provider,
                active.session.model,
                active.session.thinking_level,
            ) = previous;
            return Err(error).context("Cannot save session selection");
        }
        active.selection = selection;
        if changed {
            self.settings_changed();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn fixture() -> (tempfile::TempDir, Service) {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().join(".config/sparrow");
        tokio::fs::create_dir_all(&directory).await.unwrap();
        tokio::fs::write(
            directory.join("config.json"),
            serde_json::to_vec(&json!({
                "defaultModel":"local/plain","enabledModels":["local/*"]
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        tokio::fs::write(directory.join("models.json"), serde_json::to_vec(&json!({"providers":{
            "local":{"api":"openai-completions","baseUrl":"http://127.0.0.1:1","models":[
                {"id":"plain","name":"Plain","reasoning":false,"contextWindow":10000,"maxTokens":1000},
                {"id":"custom","name":"Custom","reasoning":true,"contextWindow":10000,"maxTokens":1000,
                    "thinkingLevelMap":{"medium":"auto","high":"deep"}}
            ]}
        }})).unwrap()).await.unwrap();
        let service = Service::new(home.path().into(), home.path().into()).unwrap();
        service
            .execute(Operation::Initialize { resume: false })
            .await
            .unwrap();
        (home, service)
    }
    #[tokio::test]
    async fn slash_provider_defaults_initialize_with_explicit_and_scoped_references() {
        for explicit in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let directory = home.path().join(".config/sparrow");
            tokio::fs::create_dir_all(&directory).await.unwrap();
            let mut config = json!({"enabledModels":["provider/name/org/model"]});
            if explicit {
                config["defaultModel"] = json!("<provider/name>/<org/model>/high");
            }
            tokio::fs::write(
                directory.join("config.json"),
                serde_json::to_vec(&config).unwrap(),
            )
            .await
            .unwrap();
            tokio::fs::write(directory.join("models.json"), serde_json::to_vec(&json!({"providers":{
                "provider/name":{"api":"openai-completions","baseUrl":"http://127.0.0.1:1","models":[
                    {"id":"org/model","name":"Model","reasoning":true,"contextWindow":10000,"maxTokens":1000}
                ]}
            }})).unwrap()).await.unwrap();
            let service = Service::new(home.path().into(), home.path().into()).unwrap();
            service
                .execute(Operation::Initialize { resume: false })
                .await
                .unwrap();
            let settings = service.settings().await.unwrap();
            assert_eq!(settings.current_model, "provider%2Fname/org/model");
            assert_eq!(
                settings.current_thinking,
                if explicit { "high" } else { "off" }
            );
            service
                .execute(Operation::SetThinking("low".into()))
                .await
                .unwrap();
            assert_eq!(service.settings().await.unwrap().current_thinking, "low");
            service.close().await.unwrap();
        }
    }

    #[tokio::test]
    async fn custom_levels_are_strict_and_current_model_survives_scope_changes() {
        let (_home, service) = fixture().await;
        let mut changes = service.subscribe_settings();
        service.changed();
        assert!(
            !changes.has_changed().unwrap(),
            "stream/state changes are not selector updates"
        );
        service
            .execute(Operation::SetModel("local/custom".into()))
            .await
            .unwrap();
        assert!(changes.has_changed().unwrap());
        let settings = service.settings().await.unwrap();
        assert_eq!(settings.thinking_levels, ["medium", "high"]);
        assert_eq!(settings.current_thinking, "medium");
        assert_eq!(settings.thinking_labels.get("medium").unwrap(), "auto");
        assert_eq!(settings.thinking_labels.get("high").unwrap(), "deep");
        service
            .execute(Operation::SetThinking("high".into()))
            .await
            .unwrap();
        assert!(
            service
                .execute(Operation::SetThinking("deep".into()))
                .await
                .err()
                .unwrap()
                .is::<InvalidSetting>()
        );
        changes.borrow_and_update();
        service
            .execute(Operation::SetModel("local/custom".into()))
            .await
            .unwrap();
        assert!(
            !changes.has_changed().unwrap(),
            "idempotent selection does not reset thinking"
        );
        let mut data = service.shared.data.lock().await;
        let active = data.as_mut().unwrap();
        active.config.enabled_models = vec!["local/plain".into()];
        drop(data);
        let settings = service.settings().await.unwrap();
        assert_eq!(
            settings
                .models
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            ["local/plain", "local/custom"]
        );
        assert_eq!(settings.current_thinking, "high");
        service.close().await.unwrap();
    }
    #[tokio::test]
    async fn failed_selection_save_restores_memory_and_does_not_publish_settings() {
        let (home, service) = fixture().await;
        let before = service.settings().await.unwrap();
        let changes = service.subscribe_settings();
        let directory = home.path().join(".local/share/sparrow");
        tokio::fs::create_dir_all(&directory).await.unwrap();
        tokio::fs::write(directory.join("sessions"), b"block directory creation")
            .await
            .unwrap();
        assert!(
            service
                .execute(Operation::SetModel("local/custom".into()))
                .await
                .is_err()
        );
        assert_eq!(service.settings().await.unwrap(), before);
        assert!(!changes.has_changed().unwrap());
        let data = service.shared.data.lock().await;
        let active = data.as_ref().unwrap();
        assert_eq!(active.session.model, "plain");
        assert_eq!(active.session.thinking_level, "off");
        drop(data);
        service.close().await.unwrap();
    }
    #[test]
    fn model_ids_distinguish_provider_slashes_from_model_namespaces() {
        let model: config::Model = serde_json::from_value(
            json!({"id":"org/model","name":"Model","reasoning":false,"contextWindow":10000,"maxTokens":1000}),
        )
        .unwrap();
        let mut selection = Selection {
            provider: "provider/name".into(),
            model,
            thinking: "off".into(),
        };
        assert_eq!(model_id(&selection), "provider%2Fname/org/model");
        selection.provider = "provider%2Fname".into();
        assert_eq!(model_id(&selection), "provider%252Fname/org/model");
    }
    #[tokio::test]
    async fn empty_authenticated_choice_set_returns_a_useful_error_and_invalid_auth_stays_hidden() {
        use crate::core::auth;
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

        let home = crate::core::test_support::configured_home();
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
        let access = format!(
            "header.{}.signature",
            URL_SAFE_NO_PAD.encode(
                serde_json::to_vec(
                    &json!({"https://api.openai.com/auth":{"chatgpt_account_id":"account"}})
                )
                .unwrap()
            )
        );
        tokio::fs::write(
            auth::path(home.path()),
            serde_json::to_vec(&json!({
                "access_token":access,
                "refresh_token":"refresh-private",
                "expires_at":0,
                "account_id":"account"
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                auth::path(home.path()),
                std::fs::Permissions::from_mode(0o600),
            )
            .unwrap();
        }
        let settings = service.subscribe_settings();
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
                .any(|model| model.provider == auth::PROVIDER)
        );
        assert!(service.call("model.cycle", json!({})).await.is_ok());
        service.close().await.unwrap();
    }
}
