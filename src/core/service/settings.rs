//! Model choices shared by interactive cycling and configuration refresh.
use super::*;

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
impl Service {
    pub(crate) fn authentication_changed(&self) {
        self.changed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let mut changes = service.subscribe();
        changes.borrow_and_update();
        service.authentication_changed();
        assert!(
            changes.has_changed().unwrap(),
            "login changes model availability without a prompt"
        );
        let choices = {
            let data = service.shared.data.lock().await;
            model_choices(data.as_ref().unwrap()).unwrap()
        };
        assert!(
            choices
                .iter()
                .any(|choice| choice.provider == auth::PROVIDER)
        );
        assert!(service.call("model.cycle", json!({})).await.is_ok());
        service.close().await.unwrap();
    }
}
