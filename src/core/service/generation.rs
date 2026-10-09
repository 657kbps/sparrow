//! IO driver for Rig's AgentRun. Only Rig decides whether to call the model,
//! dispatch tools, or finish. Session is the durable conversation authority;
//! request snapshots apply Sparrow's context/compaction policy at each boundary.
use super::{Service, sync_model_context};
use crate::core::{
    config::Selection,
    model,
    session::{Message, ToolCall, now},
};
use anyhow::{Context, Result, ensure};
use rig_agent::run::{AgentRun, AgentRunStep, InvalidToolCallAction, ModelTurn, ModelTurnOutcome};
use rig_core::message::{ToolResultContent, UserContent};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// Persist Rig's synthetic tool errors in Session, which drives request history.
fn tool_feedback(content: &UserContent) -> Result<Message> {
    let UserContent::ToolResult(result) = content else {
        anyhow::bail!("Unexpected invalid tool feedback");
    };
    let text = result
        .content
        .iter()
        .map(|part| match part {
            ToolResultContent::Text(text) => Ok(text.text.as_str()),
            _ => anyhow::bail!("Unexpected invalid tool result content"),
        })
        .collect::<Result<Vec<_>>>()?
        .join("\n");
    let timestamp = now();
    Ok(Message {
        role: "tool".into(),
        text,
        tool_call_id: result.call.to_string(),
        tool_name: result.name.to_string(),
        is_error: true,
        started_at: timestamp,
        finished_at: Some(timestamp),
        ..Message::default()
    })
}

impl Service {
    pub(super) async fn run_job(
        &self,
        selection: Selection,
        manual_compaction: bool,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let (provider, config, manager, prompt) = {
            let data = self.shared.data.lock().await;
            let active = data.as_ref().context("Agent unavailable")?;
            (
                active.models.providers[&selection.provider].clone(),
                active.config.clone(),
                active.mcp.clone(),
                active
                    .session
                    .messages
                    .last()
                    .map(|message| message.text.clone())
                    .unwrap_or_default(),
            )
        };
        if manual_compaction {
            return self
                .compact(&selection, &provider, &config, cancel, true)
                .await;
        }
        let timeouts = config.agent.timeouts();
        let mut run = AgentRun::new(prompt).max_turns(usize::MAX);
        loop {
            ensure!(!cancel.is_cancelled(), "Generation cancelled");
            match run.next_step()? {
                AgentRunStep::Done(_) => {
                    let data = self.shared.data.lock().await;
                    let active = data.as_ref().context("Agent unavailable")?;
                    active.store.save_run(&active.session.id, &run).await?;
                    return Ok(());
                }
                AgentRunStep::CallModel { turn, .. } => {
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
                    let (body, at) = {
                        let mut data = self.shared.data.lock().await;
                        let active = data.as_mut().context("Agent unavailable")?;
                        if sync_model_context(&mut active.session, &config, &manager)? {
                            active.store.save(&active.session).await?;
                        }
                        let estimate =
                            model::ContextEstimate::new(&active.session, &selection, &provider);
                        ensure!(
                            estimate.tokens() < selection.model.context_window,
                            "Context is full; start a new session or enable compaction"
                        );
                        let body = model::request(&active.session, &selection, &provider);
                        let mut message = Message::assistant();
                        message.context_usage = Some(estimate.measurement());
                        let at = active.session.messages.len();
                        active.session.messages.push(message);
                        (body, at)
                    };
                    let prepared = model::rig_request(&body, &provider)?;
                    let names: std::collections::BTreeSet<String> = prepared
                        .tools
                        .iter()
                        .map(|tool| tool.name.to_string())
                        .collect();
                    run.advertise_tools(turn, prepared.tools);
                    let response = self
                        .retry_model(at, cancel, || {
                            let body = body.clone();
                            let provider = &provider;
                            async move {
                                let mut last_update = Instant::now();
                                model::stream_response(
                                    &self.shared.client,
                                    provider,
                                    body,
                                    timeouts,
                                    cancel,
                                    |event| {
                                        let service = self.clone();
                                        let refresh =
                                            last_update.elapsed() >= Duration::from_millis(33);
                                        if refresh {
                                            last_update = Instant::now();
                                        }
                                        async move {
                                            let mut data = service.shared.data.lock().await;
                                            let active =
                                                data.as_mut().context("Agent unavailable")?;
                                            active.retry_notices.retain(|(index, _)| *index != at);
                                            model::apply_event(
                                                &mut active.session.messages[at],
                                                &event,
                                            )?;
                                            if refresh {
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
                    // The Rig service has already rejected truncation/invalid JSON.
                    // Rig validates the actual advertised tool names for this attempt.
                    let mut outcome = run.model_response(ModelTurn::from_response_parts(
                        &response,
                        names.clone(),
                        names,
                    ))?;
                    while let ModelTurnOutcome::NeedsResolution(context) = outcome {
                        // Answer every invalid call with tool feedback, not a job
                        // failure or a budgeted retry. Never guess a replacement.
                        let text = format!(
                            "Unknown or unadvertised tool `{}`. No tools in this turn were executed. Use an exact name from the allowed tools: {:?}. Do not guess or alter MCP tool names; use mcp to discover or describe tools if needed.",
                            context.tool_name, context.allowed_tools,
                        );
                        outcome =
                            run.resolve_invalid_tool_call(InvalidToolCallAction::skip(text))?;
                    }
                    let mut data = self.shared.data.lock().await;
                    let active = data.as_mut().context("Agent unavailable")?;
                    active.session.messages[at].finished_at = Some(now());
                    active.session.select(&active.selection);
                    active
                        .store
                        .save(&active.session)
                        .await
                        .context("Cannot save model response before executing tools")?;
                    active.store.save_run(&active.session.id, &run).await?;
                    self.changed();
                }
                AgentRunStep::CallTools { calls } => {
                    let first = self
                        .shared
                        .data
                        .lock()
                        .await
                        .as_ref()
                        .context("Agent unavailable")?
                        .session
                        .messages
                        .len();
                    if calls.iter().any(|call| call.preresolved_result.is_some()) {
                        // Rig skips all peers when any call is invalid. Persist all
                        // feedback without dispatching tools or asking permissions.
                        let feedback = calls
                            .iter()
                            .map(|call| {
                                tool_feedback(
                                    call.preresolved_result
                                        .as_ref()
                                        .context("Invalid tool turn contains an unresolved peer")?,
                                )
                            })
                            .collect::<Result<Vec<_>>>()?;
                        let mut data = self.shared.data.lock().await;
                        let active = data.as_mut().context("Agent unavailable")?;
                        active.session.messages.extend(feedback);
                        active.store.save(&active.session).await?;
                        self.changed();
                    } else {
                        let intentions = calls
                            .iter()
                            .map(|pending| ToolCall {
                                id: pending.tool_call.id.to_string(),
                                name: pending.tool_call.function.name.to_string(),
                                arguments: serde_json::to_string(
                                    &pending.tool_call.function.arguments,
                                )
                                .expect("Serializable tool arguments"),
                            })
                            .collect();
                        // Retain ordered permissions, conflict dependencies, safe
                        // cancellation and durable result writes for real tools.
                        self.execute_tools(intentions, &config, &manager, cancel, &selection.model)
                            .await?;
                    }
                    let data = self.shared.data.lock().await;
                    let active = data.as_ref().context("Agent unavailable")?;
                    let results = calls
                        .iter()
                        .zip(&active.session.messages[first..])
                        .map(|(pending, message)| {
                            let mut content = vec![ToolResultContent::Text(
                                rig_core::message::Text::new(&message.text),
                            )];
                            if let Some(value) = &message.structured {
                                content.push(ToolResultContent::Json {
                                    value: value.clone(),
                                });
                            }
                            for image in &message.images {
                                if let Some(url) = image["image_url"]["url"].as_str() {
                                    content.push(ToolResultContent::Image(
                                        rig_core::message::Image {
                                            data: rig_core::message::DocumentSourceKind::Url(
                                                url.into(),
                                            ),
                                            media_type: None,
                                            detail: None,
                                            native: None,
                                        },
                                    ));
                                }
                            }
                            UserContent::ToolResult(if message.is_error {
                                pending.tool_call.error_result(content)
                            } else {
                                pending.tool_call.result(content)
                            })
                        })
                        .collect();
                    run.tool_results(results)?;
                    active.store.save_run(&active.session.id, &run).await?;
                }
            }
        }
    }
}
