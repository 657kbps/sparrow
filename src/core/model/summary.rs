//! Portable compaction uses a standalone, text-only summarizer, not a replay of
//! the coding agent. Oversized history is folded in order; no history entry is
//! skipped merely to buy more output capacity. Only a complete final fold can
//! become a checkpoint (the service owns validation and atomic persistence).
use super::*;
use std::collections::VecDeque;

#[cfg(test)]
mod tests;

const SYSTEM_PROMPT: &str = include_str!("../../../assets/compact-system-prompt.md");
const TOOL_RESULT_TOKENS: u64 = 512;
const MIN_FRAGMENT_BYTES: usize = 1024;
const MAX_SUMMARY_CALLS: usize = 64;
const MAX_INPUT_RETRIES: usize = 8;

pub fn compaction_request(
    session: &Session,
    selection: &Selection,
    provider: &Provider,
    max_tokens: u64,
) -> CompletionRequest {
    // Reuse the canonical projection's checkpoint and timeline
    // partition, but do not replay its executable instructions or native state.
    let projected = projection_for(
        session,
        selection,
        provider,
        max_tokens,
        ProjectionPurpose::Summary,
    );
    let mut request = CompletionRequest::new(selection, provider, max_tokens);
    request
        .inputs
        .push(Input::instructions(SYSTEM_PROMPT.into()));
    let mut metadata = String::new();
    for input in projected.inputs {
        let workspace = matches!(&input, Input::Instructions { text, .. } if text.starts_with("[Recorded workspace"));
        if let Some(text) = transcript_entry(input) {
            if workspace {
                metadata.push_str(&text);
                metadata.push('\n');
            } else {
                // Keep provenance next to the observation it describes. It should
                // not consume a separate model call when a batch is split small.
                request.inputs.push(Input::user(format!(
                    "{}{text}",
                    std::mem::take(&mut metadata)
                )));
            }
        }
    }
    if !metadata.is_empty() {
        request.inputs.push(Input::user(metadata));
    }
    request
        .inputs
        .push(Input::user(super::super::compaction::SUMMARY_PROMPT.into()));
    request
}

fn transcript_entry(input: Input) -> Option<String> {
    match input {
        Input::Instructions { text, .. } if text.starts_with("[Recorded workspace") => Some(text),
        Input::Instructions { .. } => None, // Policy is not transcript data.
        Input::User(parts) => {
            let text = parts
                .into_iter()
                .map(|part| match part {
                    Content::Text(text) => text,
                    Content::Image(_) => {
                        "[Image omitted from text summary; original remains in session]".into()
                    }
                    Content::Audio(_) => {
                        "[Audio omitted from text summary; original remains in session]".into()
                    }
                    Content::Document(_) => {
                        "[Document omitted from text summary; original remains in session]".into()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            let label = if text.starts_with(super::super::RUNTIME_CONTEXT_PREFIX)
                || text.starts_with("[Available MCP tools changed]")
                || text.starts_with("[Available skills changed]")
            {
                "[Runtime notice]"
            } else {
                "[User]"
            };
            Some(format!("{label}\n{text}"))
        }
        Input::Assistant { text, calls, .. } => {
            // Do not serialize historical reasoning, signatures or ciphertext.
            if text.is_empty() && calls.is_empty() {
                return None;
            }
            let mut entry = format!("[Assistant]\n{text}");
            for call in calls {
                entry.push_str(&format!(
                    "\n[Tool call {}] {}({})",
                    call.id, call.name, call.arguments
                ));
            }
            Some(entry)
        }
        Input::ToolResult {
            id,
            text,
            structured,
            images,
            is_error,
        } => {
            let mut output = text;
            if let Some(value) = structured {
                output.push_str(&format!("\n{value}"));
            }
            let output = super::super::compaction::truncate_text(&output, TOOL_RESULT_TOKENS);
            Some(format!(
                "[Tool result {id}; error={is_error}; images={}]\n{output}",
                images.len()
            ))
        }
    }
}

fn text(input: &Input) -> Result<&str> {
    match input {
        Input::User(parts) if parts.len() == 1 => match &parts[0] {
            Content::Text(text) => Ok(text),
            _ => bail!("Compaction requires a text-only transcript"),
        },
        _ => bail!("Compaction requires a text-only transcript"),
    }
}

fn batch_request(
    template: &CompletionRequest,
    carry: Option<&str>,
    batch: &[String],
    max_tokens: u64,
) -> CompletionRequest {
    let mut request = template.clone();
    request
        .inputs
        .retain(|input| matches!(input, Input::Instructions { .. }));
    let mut prompt = String::new();
    if let Some(summary) = carry {
        prompt.push_str(&format!(
            "<previous-summary>\n{summary}\n</previous-summary>\n\n"
        ));
    }
    prompt.push_str("<conversation>\n");
    prompt.push_str(&batch.join("\n\n"));
    prompt.push_str("\n</conversation>\n\n");
    prompt.push_str(super::super::compaction::SUMMARY_PROMPT);
    request.inputs.push(Input::user(prompt));
    request.max_output_tokens = max_tokens;
    request.tools.clear();
    request
}

/// Move the suffix to the pending queue, never discard it. A single oversized
/// entry can be split safely because it is inert transcript text, not tool IO.
fn split_batch(batch: &mut Vec<String>, pending: &mut VecDeque<String>) -> bool {
    if batch.len() > 1 {
        let suffix = batch.split_off(batch.len().div_ceil(2));
        for entry in suffix.into_iter().rev() {
            pending.push_front(entry);
        }
        true
    } else if let Some(entry) = batch.first_mut()
        && entry.len() > MIN_FRAGMENT_BYTES
    {
        let at = entry.floor_char_boundary(entry.len() / 2);
        let suffix = entry.split_off(at);
        pending.push_front(format!(
            "[Continuation of previous transcript entry]\n{suffix}"
        ));
        true
    } else {
        false
    }
}

pub async fn summarize(
    client: &reqwest::Client,
    provider: &Provider,
    request: CompletionRequest,
    max_output_tokens: u64,
    output_budget: impl Fn(&CompletionRequest) -> u64,
    timeouts: Timeouts,
    cancel: &CancellationToken,
) -> Result<String> {
    let model_limit = max_output_tokens.max(1);
    let initial_tokens = request.max_output_tokens.max(1).min(model_limit);
    let mut target_tokens = initial_tokens;
    let mut batch = request
        .inputs
        .iter()
        .filter(|input| !matches!(input, Input::Instructions { .. }))
        .map(text)
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        batch.pop() == Some(super::super::compaction::SUMMARY_PROMPT),
        "Missing compaction summary prompt"
    );
    let mut batch: Vec<String> = batch.into_iter().map(str::to_owned).collect();
    ensure!(!batch.is_empty(), "No conversation to summarize");
    // Drop the original transcript from the template once. Cloning the entire
    // source history for every budget probe would make multi-batch recovery costly.
    let mut request = request;
    request
        .inputs
        .retain(|input| matches!(input, Input::Instructions { .. }));
    request.tools.clear();
    let mut pending = VecDeque::new();
    let mut carry: Option<String> = None;
    let mut calls = 0;
    let mut input_retries = 0;
    let mut completed_batches = 0;
    let mut upstream_error: Option<anyhow::Error> = None;
    loop {
        ensure!(!cancel.is_cancelled(), "Compaction cancelled");
        let mut current = batch_request(&request, carry.as_deref(), &batch, target_tokens);
        let output_limit = output_budget(&current).min(model_limit);
        let mut reservation_tokens = target_tokens;
        if output_limit < target_tokens {
            let empty = batch_request(&request, carry.as_deref(), &[], target_tokens);
            let capacity_without_batch = output_budget(&empty).min(model_limit);
            if capacity_without_batch > 0 && target_tokens >= capacity_without_batch {
                // The target exhausts even the capacity advertised without this
                // batch. Reserve a share for transcript text instead of demanding
                // that ceiling from every batch and fragmenting the whole history.
                // This is a reservation, not a lower generation ceiling: output
                // recovery can still use all of the current request's capacity.
                reservation_tokens = capacity_without_batch.div_ceil(2);
            }
        }
        if output_limit < reservation_tokens && split_batch(&mut batch, &mut pending) {
            // Reserve feasible output space *before* dispatch. Reasoning and
            // visible text share this budget; avoid starved summary requests.
            tokio::task::yield_now().await;
            continue;
        }
        if output_limit == 0 {
            let error = anyhow::anyhow!(
                "Compaction summary and smallest transcript fragment exceed the context window"
            );
            return Err(upstream_error.map_or(error, |upstream| upstream.context(
                "Cannot fit compaction summary and smallest transcript fragment in the context window"
            )));
        }
        current.max_output_tokens = target_tokens.min(output_limit);
        loop {
            ensure!(!cancel.is_cancelled(), "Compaction cancelled");
            ensure!(
                calls < MAX_SUMMARY_CALLS,
                "Compaction exceeded its {MAX_SUMMARY_CALLS}-call summary limit; original context was preserved"
            );
            calls += 1;
            let result = complete_text(
                client,
                provider,
                current.clone(),
                timeouts,
                cancel,
                "Compaction",
            )
            .await;
            match result {
                Ok(summary) => {
                    completed_batches += 1;
                    crate::logging::log(
                        crate::logging::Level::Info,
                        "Compaction summary batch completed",
                        json!({"calls": calls, "completedBatches": completed_batches,
                            "pendingEntries": pending.len(), "maxTokens": current.max_output_tokens,
                            "outputLimit": output_limit}),
                    );
                    if pending.is_empty() {
                        return Ok(summary);
                    }
                    // Commit only to this attempt's local carry, never to the session.
                    carry = Some(summary);
                    batch = pending.drain(..).collect();
                    // Reuse the budget that actually succeeded, not a larger
                    // configured target this batch could never accommodate.
                    target_tokens = current.max_output_tokens;
                    upstream_error = None;
                    break;
                }
                Err(error) if error.is::<OutputTokenLimit>() && !cancel.is_cancelled() => {
                    if current.max_output_tokens < output_limit {
                        current.max_output_tokens = current
                            .max_output_tokens
                            .saturating_mul(2)
                            .min(output_limit);
                        continue;
                    }
                    let error = error.context(format!(
                        "Compaction summary remained incomplete at its {output_limit}-token output ceiling"
                    ));
                    if output_limit == model_limit || !split_batch(&mut batch, &mut pending) {
                        return Err(error);
                    }
                    target_tokens = target_tokens
                        .max(output_limit.saturating_mul(2))
                        .min(model_limit);
                    upstream_error = Some(error);
                    crate::logging::log(
                        crate::logging::Level::Warn,
                        "Splitting compaction transcript without discarding history",
                        json!({"reason": "outputCapacity", "calls": calls, "completedBatches": completed_batches,
                            "pendingEntries": pending.len(), "targetOutputTokens": target_tokens}),
                    );
                    break;
                }
                Err(error)
                    if error.is::<InputContextLimit>()
                        && input_retries < MAX_INPUT_RETRIES
                        && !cancel.is_cancelled() =>
                {
                    input_retries += 1;
                    if !split_batch(&mut batch, &mut pending) {
                        return Err(error.context("Cannot split compaction transcript further; original context was preserved"));
                    }
                    upstream_error = Some(error);
                    crate::logging::log(
                        crate::logging::Level::Warn,
                        "Splitting compaction transcript without discarding history",
                        json!({"reason": "providerInputLimit", "calls": calls, "inputRetries": input_retries,
                            "completedBatches": completed_batches, "pendingEntries": pending.len()}),
                    );
                    break;
                }
                Err(error) => return Err(error),
            }
        }
        tokio::task::yield_now().await;
    }
}
