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
            {
                let mut data = self.shared.data.lock().await;
                let active = data.as_mut().context("Agent unavailable")?;
                if sync_model_context(&mut active.session, &config, &manager)? {
                    drop(
                        self.checkpoint_locked(data)
                            .await
                            .context("Cannot save context changes before manual compaction")?,
                    );
                }
            }
            return self
                .compact(&selection, &provider, &config, cancel, true)
                .await;
        }
        let timeouts = config.agent.timeouts();
        let mut run = AgentRun::new(prompt)
            .max_turns(usize::MAX)
            .max_consecutive_malformed_tool_calls(2);
        let mut invalid_tool_turns = 0usize;
        loop {
            ensure!(!cancel.is_cancelled(), "Generation cancelled");
            match run.next_step()? {
                AgentRunStep::Done(_) => return Ok(()),
                AgentRunStep::CallModel { turn, .. } => {
                    let mut compacted_for_output = false;
                    let (response, names, at) = loop {
                        self.sync_runtime_context().await?;
                        {
                            let mut data = self.shared.data.lock().await;
                            let active = data.as_mut().context("Agent unavailable")?;
                            if sync_model_context(&mut active.session, &config, &manager)? {
                                drop(
                                    self.checkpoint_locked(data)
                                        .await
                                        .context("Cannot save MCP context changes")?,
                                );
                            }
                        }
                        let generation_before = {
                            let data = self.shared.data.lock().await;
                            data.as_ref()
                                .context("Agent unavailable")?
                                .session
                                .context_generation
                        };
                        if compacted_for_output {
                            self.compact_for_output_budget(&selection, &provider, &config, cancel)
                                .await?;
                        } else {
                            self.compact(&selection, &provider, &config, cancel, false)
                                .await?;
                        }
                        // Compaction can move first_kept past the last notice.
                        self.sync_runtime_context().await?;
                        let (body, at, can_compact_for_output) = {
                            let mut data = self.shared.data.lock().await;
                            let active = data.as_mut().context("Agent unavailable")?;
                            if sync_model_context(&mut active.session, &config, &manager)? {
                                data = self.checkpoint_locked(data).await?;
                            }
                            let active = data.as_mut().context("Agent unavailable")?;
                            let estimate =
                                model::ContextEstimate::new(&active.session, &selection, &provider);
                            ensure!(
                                estimate.usage_source() != model::UsageSource::Unknown,
                                "Cannot estimate unsupported native context items or media"
                            );
                            let window =
                                crate::core::compaction::usable_context_window(&selection.model);
                            ensure!(
                                window == 0 || estimate.tokens() < window,
                                "Context is full; start a new session or enable compaction"
                            );
                            let body = model::request(&active.session, &selection, &provider);
                            let at = active.session.messages.len();
                            let can_compact_for_output = !compacted_for_output
                                && config.compaction.enabled
                                && active.session.context_generation == generation_before
                                && body.max_output_tokens < selection.model.max_tokens
                                && at > active.session.first_kept + 1
                                && estimate.tokens() > crate::core::compaction::MIN_OUTPUT_TOKENS;
                            let mut message = Message::assistant();
                            message.context_usage = Some(estimate.measurement());
                            active.session.messages.push(message);
                            (body, at, can_compact_for_output)
                        };
                        let prepared = model::rig_request(&body, &provider)?;
                        let names: std::collections::BTreeSet<String> = prepared
                            .tools
                            .iter()
                            .map(|tool| tool.name.to_string())
                            .collect();
                        run.advertise_tools(turn, prepared.tools);
                        let result = self
                            .retry_model(at, cancel, || {
                                let body = body.clone();
                                let provider = &provider;
                                let attempt = uuid::Uuid::new_v4().to_string();
                                async move {
                                    {
                                        let mut data = self.shared.data.lock().await;
                                        data.as_mut()
                                            .context("Agent unavailable")?
                                            .session
                                            .messages[at]
                                            .id = attempt.clone();
                                    }
                                    let mut last_update = Instant::now();
                                    model::stream_response(
                                        &self.shared.client,
                                        provider,
                                        body,
                                        timeouts,
                                        cancel,
                                        |event| {
                                            let service = self.clone();
                                            let attempt = attempt.clone();
                                            let refresh =
                                                last_update.elapsed() >= Duration::from_millis(33);
                                            if refresh {
                                                last_update = Instant::now();
                                            }
                                            async move {
                                                let mut data = service.shared.data.lock().await;
                                                let active =
                                                    data.as_mut().context("Agent unavailable")?;
                                                active
                                                    .retry_notices
                                                    .retain(|(index, _)| *index != at);
                                                let message = &mut active.session.messages[at];
                                                let old_text = message.text.len();
                                                let old_reasoning = message.reasoning.len();
                                                let replace = match &event {
                                                    model::StreamEvent::Content {
                                                        text,
                                                        reasoning,
                                                    } => {
                                                        !text.starts_with(&message.text)
                                                            || !reasoning
                                                                .starts_with(&message.reasoning)
                                                    }
                                                    _ => false,
                                                };
                                                model::apply_event(message, &event)?;
                                                if service.shared.events.receiver_count() > 0
                                                    && (replace
                                                        || message.text.len() != old_text
                                                        || message.reasoning.len() != old_reasoning)
                                                {
                                                    service.emit(crate::core::Event::Content {
                                                        index: at,
                                                        attempt,
                                                        replace,
                                                        text: message.text
                                                            [if replace { 0 } else { old_text }..]
                                                            .to_owned(),
                                                        reasoning: message.reasoning[if replace {
                                                            0
                                                        } else {
                                                            old_reasoning
                                                        }..]
                                                            .to_owned(),
                                                    });
                                                }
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
                            .await;
                        match result {
                            Ok(response) => break (response, names, at),
                            Err(error)
                                if error.is::<model::OutputTokenLimit>()
                                    && !cancel.is_cancelled()
                                    && can_compact_for_output =>
                            {
                                {
                                    let mut data = self.shared.data.lock().await;
                                    let active = data.as_mut().context("Agent unavailable")?;
                                    active.session.messages.truncate(at);
                                    active.retry_notices.retain(|(index, _)| *index != at);
                                }
                                self.changed();
                                compacted_for_output = true;
                            }
                            Err(error) => return Err(error),
                        }
                    };
                    // The Rig service has already rejected truncation and invalid
                    // finish reasons. Complete malformed calls get bounded feedback.
                    // Rig validates the actual advertised tool names for this attempt.
                    // Count the whole response, not only Rig's unresolved calls:
                    // a skipped unknown peer otherwise hides malformed arguments
                    // from the SDK's consecutive-malformed counter.
                    let invalid = response
                        .tool_calls()
                        .any(|call| call.function.invalid_arguments.is_some());
                    invalid_tool_turns = if invalid {
                        invalid_tool_turns.saturating_add(1)
                    } else {
                        0
                    };
                    ensure!(
                        invalid_tool_turns <= 2,
                        "Model tool-call repair limit exhausted after two corrective followups; no tools in the invalid batch were executed"
                    );
                    let mut outcome = run.model_response(ModelTurn::from_response_parts(
                        &response,
                        names.clone(),
                        names,
                    ))?;
                    while let ModelTurnOutcome::NeedsResolution(context) = outcome {
                        // Answer every invalid call with tool feedback, not a job
                        // failure or a budgeted retry. Never guess a replacement.
                        let discovery = if context.allowed_tools.iter().any(|name| name == "read") {
                            " For file discovery, read an allowed directory path to list its immediate entries instead of guessing paths or invoking an unavailable shell."
                        } else {
                            ""
                        };
                        let text = format!(
                            "Unknown or unadvertised tool `{}`. No tools in this turn were executed. Use an exact name from the allowed tools: {:?}. Do not guess or alter MCP tool names; use mcp to discover or describe tools if needed.{discovery}",
                            context.tool_name, context.allowed_tools,
                        );
                        outcome =
                            run.resolve_invalid_tool_call(InvalidToolCallAction::skip(text))?;
                    }
                    let mut data = self.shared.data.lock().await;
                    let active = data.as_mut().context("Agent unavailable")?;
                    active.session.messages[at].finished_at = Some(now());
                    active.session.select(&active.selection);
                    data = self
                        .checkpoint_locked(data)
                        .await
                        .context("Cannot save model response before executing tools")?;
                    let active = data.as_mut().context("Agent unavailable")?;
                    self.emit_message(at, &active.session.messages[at]);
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
                    if calls
                        .iter()
                        .any(|call| call.tool_call.function.invalid_arguments.is_some())
                    {
                        // One malformed call invalidates the entire batch: never
                        // execute a valid peer while the model repairs its turn.
                        let mut data = self.shared.data.lock().await;
                        let active = data.as_mut().context("Agent unavailable")?;
                        for call in &calls {
                            let timestamp = now();
                            active.session.messages.push(Message {
                                role: "tool".into(), tool_call_id: call.tool_call.id.to_string(),
                                tool_name: call.tool_call.function.name.to_string(), is_error: true,
                                text: "No tools in this batch were executed: at least one call had malformed/non-object JSON arguments. Reissue a complete JSON object for each intended call. Do not repeat previously executed side effects.".into(),
                                started_at: timestamp, finished_at: Some(timestamp), ..Message::default()
                            });
                        }
                        data = self.checkpoint_locked(data).await?;
                        let active = data.as_mut().context("Agent unavailable")?;
                        for (index, message) in
                            active.session.messages.iter().enumerate().skip(first)
                        {
                            self.emit_message(index, message);
                        }
                        self.changed();
                    } else if calls.iter().any(|call| call.preresolved_result.is_some()) {
                        // Rig skips all peers when any call is invalid. Persist all
                        // feedback without dispatching tools.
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
                        data = self.checkpoint_locked(data).await?;
                        let active = data.as_mut().context("Agent unavailable")?;
                        for (index, message) in
                            active.session.messages.iter().enumerate().skip(first)
                        {
                            self.emit_message(index, message);
                        }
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
                        // Retain conflict dependencies, safe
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
                }
            }
        }
    }
}
