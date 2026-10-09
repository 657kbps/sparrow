//! Model metadata updates are independent of jobs, MCP and configuration reload.
use super::*;

impl Service {
    pub(crate) fn authentication_changed(&self) {
        // Login availability changes immediately; model metadata has an
        // independent lifecycle and is never refreshed as a login side effect.
        self.settings_changed();
    }
    pub(super) fn log_catalog_failure(&self, error: &anyhow::Error) {
        log(
            Level::Warn,
            "Model catalog refresh failed; keeping local models",
            json!({"error":error.to_string()}),
        );
    }
    pub(super) fn schedule_catalog_refresh(&self) {
        if self.shared.closing.load(Ordering::Relaxed)
            || !self.shared.models_catalog.network_enabled()
        {
            return;
        }
        let mut task = self
            .shared
            .models_catalog_task
            .lock()
            .expect("Catalog task lock");
        if task.as_ref().is_some_and(|task| !task.is_finished()) {
            self.shared.models_catalog_wake.notify_one();
            return;
        }
        let service = self.clone();
        *task = Some(tokio::spawn(async move {
            loop {
                let result = service.refresh_model_catalog().await;
                let delay = if result.is_ok() {
                    super::super::model_catalog::REFRESH_INTERVAL
                } else {
                    Duration::from_secs(5 * 60)
                };
                if let Err(error) = result
                    && !service.shared.exit.is_cancelled()
                {
                    service.log_catalog_failure(&error);
                }
                tokio::select! {
                    biased;
                    _ = service.shared.exit.cancelled() => break,
                    _ = service.shared.models_catalog_wake.notified() => {},
                    _ = tokio::time::sleep(delay) => {},
                }
            }
        }));
    }
    pub(super) fn stop_catalog_refresh(&self) {
        if let Some(task) = self
            .shared
            .models_catalog_task
            .lock()
            .expect("Catalog task lock")
            .take()
        {
            task.abort();
        }
    }
    async fn refresh_model_catalog(&self) -> Result<()> {
        let (settings, overrides) = {
            let data = self.shared.data.lock().await;
            let active = data.as_ref().context("Initialize the agent first")?;
            (
                active.config.model_catalog.clone(),
                active.models.overrides.clone(),
            )
        };
        self.shared
            .models_catalog
            .refresh(&self.shared.home, &settings, false, &self.shared.exit)
            .await?;
        let mut models = config::catalog_models(&self.shared.home, &settings, &overrides).await?;
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Initialize the agent first")?;
        ensure!(
            !self.shared.closing.load(Ordering::Relaxed),
            "Core is shutting down"
        );
        // A concurrent /reload owns its newer settings. Never publish a stale
        // composition or change the model the user selected while we downloaded.
        if active.config.model_catalog != settings || active.models.overrides != overrides {
            return Ok(());
        }
        if models
            .find(&active.selection.provider, &active.selection.model.id)
            .is_none()
            && let Some(provider) = models.providers.get_mut(&active.selection.provider)
        {
            // A catalog deletion doesn't interrupt the current conversation.
            // Explicit user removals still take effect through /reload.
            provider.models.push(active.selection.model.clone());
        }
        if serde_json::to_value(&models)? == serde_json::to_value(&active.models)? {
            return Ok(());
        }
        let selection = models.fallback_selection(&active.config, Some(&active.selection))?;
        active.models = models;
        active.selection = selection;
        active.session.select(&active.selection);
        self.settings_changed();
        log(
            Level::Info,
            "Model catalog updated",
            json!({"provider": super::super::auth::PROVIDER}),
        );
        Ok(())
    }
}

#[cfg(test)]
#[path = "catalog_service_test.rs"]
mod tests;
