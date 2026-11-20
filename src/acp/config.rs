//! Standard ACP selectors, independent from Sparrow's state metadata.
use super::*;
use crate::core::{InvalidSetting, PermissionMode, SessionSettings};

#[derive(Default)]
pub(super) struct ConfigUpdates {
    last: Mutex<Option<Vec<SessionConfigOption>>>,
    started: AtomicBool,
    stop: CancellationToken,
}
impl ConfigUpdates {
    pub(super) fn close(&self) {
        self.stop.cancel();
    }
}
fn options(settings: SessionSettings) -> Vec<SessionConfigOption> {
    vec![
        SessionConfigOption::select(
            "model",
            "Model",
            settings.current_model,
            settings
                .models
                .into_iter()
                .map(|model| {
                    SessionConfigSelectOption::new(model.id, model.name).description(model.provider)
                })
                .collect::<Vec<_>>(),
        )
        .category(SessionConfigOptionCategory::Model),
        SessionConfigOption::select(
            "thought_level",
            "Thinking level",
            settings.current_thinking,
            settings
                .thinking_levels
                .into_iter()
                .map(|level| {
                    let name = settings
                        .thinking_labels
                        .get(&level)
                        .cloned()
                        .unwrap_or_else(|| level.clone());
                    SessionConfigSelectOption::new(level, name)
                })
                .collect::<Vec<_>>(),
        )
        .category(SessionConfigOptionCategory::ThoughtLevel),
        SessionConfigOption::select(
            "permission_mode",
            "Permission mode",
            settings.permission_mode.as_str(),
            vec![
                SessionConfigSelectOption::new("read_only", "Read-only")
                    .description("Allow read and search tools only"),
                SessionConfigSelectOption::new("workspace_write", "Workspace write").description(
                    "Confine writes and shell commands to the workspace and private temp",
                ),
                SessionConfigSelectOption::new("full_access", "Full access")
                    .description("Disable the write sandbox and skip permission prompts"),
            ],
        )
        .category(SessionConfigOptionCategory::Mode),
    ]
}
async fn publish(
    service: &Service,
    updates: &ConfigUpdates,
    id: &str,
    cx: &ConnectionTo<Client>,
) -> AcpResult<Vec<SessionConfigOption>> {
    // Serialize reads and publication so a delayed reader cannot overwrite a
    // newer configuration. Only selectors (not text deltas) use this watch.
    let mut last = updates.last.lock().await;
    let next = options(service.settings().await.map_err(domain_error)?);
    if last.as_ref() != Some(&next) && !updates.stop.is_cancelled() {
        notify(
            cx,
            id,
            SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(next.clone())),
        )?;
        *last = Some(next.clone());
    }
    Ok(next)
}
impl Server {
    pub(super) async fn config_options(
        &self,
        session: &Session,
        cx: &ConnectionTo<Client>,
    ) -> AcpResult<Vec<SessionConfigOption>> {
        // Subscribe before reading the initial snapshot: a catalog/login update
        // between the response and task startup must not be lost.
        let mut changes = session.service.subscribe_settings();
        let id = session
            .service
            .state()
            .await
            .map_err(domain_error)?
            .session_id;
        let current = publish(&session.service, &session.config, &id, cx).await?;
        if !session.config.started.swap(true, Ordering::AcqRel) {
            let service = session.service.clone();
            let updates = session.config.clone();
            let closing = self.closing.clone();
            let connection = cx.clone();
            cx.spawn(async move {
                loop {
                    tokio::select! {
                        biased;
                        _ = closing.cancelled() => break,
                        _ = updates.stop.cancelled() => break,
                        result = changes.changed() => { if result.is_err() { break; } }
                    }
                    tokio::select! {
                        biased;
                        _ = closing.cancelled() => break,
                        _ = updates.stop.cancelled() => break,
                        result = publish(&service, &updates, &id, &connection) => { result?; }
                    }
                }
                Ok(())
            })?;
        }
        Ok(current)
    }
    pub(super) async fn set_config_option(
        &self,
        request: SetSessionConfigOptionRequest,
        cx: &ConnectionTo<Client>,
    ) -> AcpResult<AgentResponse> {
        let session = self.session(&request.session_id).await?;
        let SessionConfigOptionValue::ValueId { value } = request.value else {
            return Err(invalid("Expected a select option value ID"));
        };
        let operation = match request.config_id.to_string().as_str() {
            "model" => Operation::SetModel(value.to_string()),
            "thought_level" => Operation::SetThinking(value.to_string()),
            "permission_mode" => Operation::SetPermissionMode(
                PermissionMode::parse(&value.to_string())
                    .ok_or_else(|| invalid("Unknown permission mode"))?,
            ),
            _ => return Err(invalid("Unknown configuration option ID")),
        };
        session.service.execute(operation).await.map_err(|error| {
            if error.is::<InvalidSetting>() {
                invalid(error.to_string())
            } else {
                domain_error(error)
            }
        })?;
        // The full updated set is sent before the response, including thinking
        // levels that may have changed as a consequence of model selection.
        let options = self.config_options(&session, cx).await?;
        Ok(AgentResponse::SetSessionConfigOptionResponse(
            SetSessionConfigOptionResponse::new(options),
        ))
    }
}
