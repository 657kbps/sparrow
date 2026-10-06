//! Foreground model/tool turn loop. The selection and configuration are fixed
//! for the entire job, even if the UI cycles its live selection meanwhile.
use super::{Service, sync_model_context};
use crate::{
    core::{
        config::Selection,
        model,
        session::{Message, now},
    },
    logging::{Level, log},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::json;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

impl Service {
    pub(super) async fn run_job(
        &self,
        selection: Selection,
        manual_compaction: bool,
        cancel: &CancellationToken,
    ) -> Result<()> {
        // Fixed for this entire turn, including tools and compaction; live selection may change.
        let (provider, config, manager) = {
            let data = self.shared.data.lock().await;
            let active = data.as_ref().context("Agent unavailable")?;
            (
                active.models.providers[&selection.provider].clone(),
                active.config.clone(),
                active.mcp.clone(),
            )
        };
        let timeouts = config.agent.timeouts();
        if manual_compaction {
            return self
                .compact(&selection, &provider, &config, cancel, true)
                .await;
        }
        loop {
            ensure!(!cancel.is_cancelled(), "Generation cancelled");
            {
                let mut data = self.shared.data.lock().await;
                let active = data.as_mut().context("Agent unavailable")?;
                if sync_model_context(&mut active.session, &config, &manager)? {
                    active
                        .store
                        .save(&active.session)
                        .await
                        .context("Cannot save MCP context changes")?;
                }
            }
            self.compact(&selection, &provider, &config, cancel, false)
                .await?;
            let (body, message_index) = {
                let mut data = self.shared.data.lock().await;
                let active = data.as_mut().context("Agent unavailable")?;
                // Compaction can await a model while runtime MCP switches or
                // discovery finish. Sync again under the request-building lock
                // so the estimate and emitted request see the same latest context.
                if sync_model_context(&mut active.session, &config, &manager)? {
                    active
                        .store
                        .save(&active.session)
                        .await
                        .context("Cannot save MCP context changes")?;
                }
                let estimate = model::ContextEstimate::new(&active.session, &selection, &provider);
                ensure!(
                    estimate.tokens() < selection.model.context_window,
                    "Context is full; start a new session or enable compaction"
                );
                let body = model::request(&active.session, &selection, &provider);
                let mut message = Message::assistant();
                message.context_usage = Some(estimate.measurement());
                let message_index = active.session.messages.len();
                active.session.messages.push(message);
                log(
                    Level::Info,
                    "Model turn requested",
                    json!({
                        "sessionId":active.session.id,"messageIndex":active.session.messages.len()-1,
                        "provider":selection.provider,"model":selection.model.id,"protocol":provider.api,
                    }),
                );
                (body, message_index)
            };
            let finish_reason = self
                .retry_model(message_index, cancel, || {
                    // Replay the identical request, not a continuation containing
                    // failed text, usage, provider state or partial tool calls.
                    let body = body.clone();
                    let provider = &provider;
                    async move {
                        let mut last_update = Instant::now();
                        model::stream(
                            &self.shared.client,
                            provider,
                            body,
                            timeouts,
                            cancel,
                            |chunk| {
                                let service = self.clone();
                                let refresh = last_update.elapsed() >= Duration::from_millis(33);
                                if refresh {
                                    last_update = Instant::now();
                                }
                                async move {
                                    let mut data = service.shared.data.lock().await;
                                    let active = data.as_mut().context("Agent unavailable")?;
                                    let cleared_retries = if !active.retry_notices.is_empty() {
                                        let before = active.retry_notices.len();
                                        active
                                            .retry_notices
                                            .retain(|(index, _)| *index != message_index);
                                        active.retry_notices.len() < before
                                    } else {
                                        false
                                    };
                                    model::apply_event(
                                        &mut active.session.messages[message_index],
                                        &chunk,
                                    )?;
                                    if refresh || cleared_retries {
                                        service.changed();
                                    }
                                    Ok(())
                                }
                            },
                        )
                        .await
                    }
                })
                .await?;
            match finish_reason {
                model::FinishReason::Stop | model::FinishReason::ToolCalls => {}
                model::FinishReason::Length => bail!(
                    "Model response reached the output token limit; tool calls were not executed"
                ),
                model::FinishReason::ContentFilter => bail!(
                    "Model response was blocked by content filtering; tool calls were not executed"
                ),
                _ => {
                    bail!("Model response did not complete normally; tool calls were not executed")
                }
            }
            let calls = {
                let mut data = self.shared.data.lock().await;
                let active = data.as_mut().context("Agent unavailable")?;
                let message = active
                    .session
                    .messages
                    .last_mut()
                    .context("Missing assistant message")?;
                message.finished_at = Some(now());
                let calls = message.calls.clone();
                log(
                    Level::Info,
                    "Model turn completed before tool checkpoint",
                    json!({
                        "sessionId":active.session.id,"messageIndex":active.session.messages.len()-1,
                        "toolCount":calls.len(),
                        "toolArgumentBytes":calls.iter().map(|call| call.arguments.len()).collect::<Vec<_>>(),
                    }),
                );
                // Persist every tool intention before permission waits or side effects.
                active.session.select(&active.selection);
                active
                    .store
                    .save(&active.session)
                    .await
                    .context("Cannot save model response before executing tools")?;
                self.changed();
                log(
                    Level::Info,
                    "Model tool intentions saved",
                    json!({
                        "sessionId":active.session.id,"toolCount":calls.len(),
                    }),
                );
                calls
            };
            if calls.is_empty() {
                return Ok(());
            }
            self.execute_tools(calls, &config, &manager, cancel, &selection.model)
                .await?;
        }
    }
}
