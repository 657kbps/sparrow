//! Prepare immutable snapshots, run a Rig backend without the session lock,
//! then validate and persist before installing the authoritative checkpoint.
#[cfg(test)]
mod tests;

use super::Service;
use crate::{
    core::{
        CompactionState,
        compaction::{self, ContextCheckpoint},
        config::{self, Config, Selection},
        model,
        session::{Message, item, now},
    },
    protocol::ItemKind,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::json;
use std::{future::Future, time::Duration};
use tokio_util::sync::CancellationToken;

const COMPACTION_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_COMPACTION_ATTEMPTS: usize = 2;

/// A fresh summary attempt gets its own deadline, including transport retries
/// and input/output recovery. Only a total deadline expiry retries the attempt.
async fn summarize_with_timeout<F, Fut>(
    session_id: &str,
    cancel: &CancellationToken,
    mut summarize: F,
) -> Result<String>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<String>>,
{
    let mut attempt = 1;
    loop {
        ensure!(!cancel.is_cancelled(), "Compaction cancelled");
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("Compaction cancelled"),
            result = tokio::time::timeout(COMPACTION_ATTEMPT_TIMEOUT, summarize()) => result,
        };
        match result {
            Ok(result) => return result,
            Err(error) if attempt == MAX_COMPACTION_ATTEMPTS => {
                return Err(error).context(format!(
                    "Compaction exceeded its total time limit after {attempt} attempts ({} seconds each)",
                    COMPACTION_ATTEMPT_TIMEOUT.as_secs()
                ));
            }
            Err(_) => {
                crate::logging::log(
                    crate::logging::Level::Warn,
                    "Compaction exceeded its total time limit; retrying once",
                    json!({
                        "sessionId": session_id, "attempt": attempt,
                        "maxAttempts": MAX_COMPACTION_ATTEMPTS,
                        "timeoutSeconds": COMPACTION_ATTEMPT_TIMEOUT.as_secs(),
                    }),
                );
                attempt += 1;
            }
        }
    }
}

struct PreparedCompaction {
    id: String,
    session_id: String,
    generation: u64,
    revision: model::ContextEstimate,
    source: compaction::Source,
    covers: String,
    snapshot_last: String,
    request: model::CompletionRequest,
    notice_index: usize,
    at: usize,
}

impl Service {
    pub(super) async fn compact(
        &self,
        selection: &Selection,
        provider: &config::Provider,
        config: &Config,
        cancel: &CancellationToken,
        force: bool,
    ) -> Result<()> {
        self.compact_with_mode(selection, provider, config, cancel, force, false)
            .await
    }

    pub(super) async fn compact_for_output_budget(
        &self,
        selection: &Selection,
        provider: &config::Provider,
        config: &Config,
        cancel: &CancellationToken,
    ) -> Result<()> {
        self.compact_with_mode(selection, provider, config, cancel, false, true)
            .await
    }

    async fn compact_with_mode(
        &self,
        selection: &Selection,
        provider: &config::Provider,
        config: &Config,
        cancel: &CancellationToken,
        force: bool,
        output_starved: bool,
    ) -> Result<()> {
        let plan = {
            let mut data = self.shared.data.lock().await;
            let active = data.as_mut().context("Agent unavailable")?;
            let source = model::context_source(selection, provider);
            if let Some(checkpoint) = active.session.active_checkpoint() {
                checkpoint.validate(&active.session)?;
            }
            let estimate = model::ContextEstimate::new(&active.session, selection, provider);
            let decision = if output_starved && config.compaction.enabled {
                compaction::Decision::Compact {
                    reason: compaction::TriggerReason::OutputBudget,
                    phase: compaction::Phase::BeforeModel,
                    limit: estimate.tokens(),
                    usage: estimate.tokens(),
                }
            } else {
                compaction::decide_with_previous_window(
                    &config.compaction,
                    &selection.model,
                    estimate.tokens(),
                    force,
                    estimate.previous_window(),
                )
            };
            let compaction::Decision::Compact {
                reason,
                phase,
                limit,
                usage,
            } = decision
            else {
                return Ok(());
            };
            if active.session.messages.is_empty() {
                ensure!(!force, "No conversation to compact");
                return Ok(());
            }
            ensure!(!cancel.is_cancelled(), "Compaction cancelled");
            ensure!(
                estimate.usage_source() != model::UsageSource::Unknown,
                "Cannot estimate unsupported native context items"
            );
            let mut pending = active.session.clone();
            pending.ensure_message_ids();
            let budget =
                compaction::tail_budget(config.compaction.keep_recent_tokens, &selection.model);
            let active_len = pending.messages.len().saturating_sub(pending.first_kept);
            let tail = compaction::recent_tail_start(
                pending.messages.iter().skip(pending.first_kept),
                budget,
            );
            let tail = if tail < active_len {
                pending.first_kept + tail
            } else {
                pending.messages.len()
            };
            let mut summary_source = pending.clone();
            summary_source.messages.truncate(tail);
            let covers = pending.messages[tail - 1].id.clone();
            let snapshot_last = pending
                .messages
                .last()
                .expect("Nonempty history")
                .id
                .clone();
            let request = model::compaction_request(
                &summary_source,
                selection,
                provider,
                config
                    .compaction
                    .summary_max_tokens
                    .min(selection.model.max_tokens),
            );
            let mut notice = item(ItemKind::Notice, "Compacting context".into());
            notice.status = Some("compacting".into());
            notice.started_at = Some(now());
            let id = uuid::Uuid::new_v4().to_string();
            let at = pending.messages.len();
            pending.notices.push((at, notice));
            pending.select(&active.selection);
            active
                .store
                .save_cancellable(&pending, cancel)
                .await
                .context("Cannot save session before compacting context")?;
            active.session = pending;
            crate::logging::log(
                crate::logging::Level::Info,
                "Compaction started",
                json!({
                    "sessionId": active.session.id, "contextGeneration": active.session.context_generation,
                    "triggerReason": reason, "phase": phase, "activeTokens": usage,
                    "usageSource": estimate.usage_source(), "usage": estimate.diagnostics(), "threshold": limit,
                    "effectiveContextWindow": selection.model.effective_context_window(),
                    "thresholdSource": if config.compaction.auto_compact_token_limit.is_some() { "config" } else { "model" }
                }),
            );
            self.changed();
            self.emit_compaction(active, id.clone(), CompactionState::Started);
            PreparedCompaction {
                id,
                session_id: active.session.id.clone(),
                generation: active.session.context_generation,
                source,
                covers,
                snapshot_last,
                request,
                revision: estimate,
                at,
                notice_index: active.session.notices.len() - 1,
            }
        };
        // Never holds the data lock. Each timeout retry starts from the same
        // immutable snapshot with fresh summary and transport-retry state.
        let result = summarize_with_timeout(&plan.session_id, cancel, || {
            self.retry_model(plan.at, cancel, || {
                model::summarize(
                    &self.shared.client,
                    provider,
                    plan.request.clone(),
                    selection.model.max_tokens,
                    |request| plan.revision.output_limit(request, selection),
                    config.agent.timeouts(),
                    cancel,
                )
            })
        })
        .await;
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Agent unavailable")?;
        // A late response cannot even mark a notice in a different session.
        ensure!(
            active.session.id == plan.session_id
                && active.session.context_generation == plan.generation,
            "Compaction snapshot is stale"
        );
        // A total timeout can drop retry_model before it clears its notices.
        // Success on a fresh attempt must also clear the abandoned attempt's UI.
        if result.is_ok() {
            active.retry_notices.retain(|(index, _)| *index != plan.at);
        }
        let current_source = model::context_source(
            &active.selection,
            &active.models.providers[&active.selection.provider],
        );
        let current =
            model::ContextEstimate::new(&active.session, selection, provider).measurement();
        let prepared = plan.revision.measurement();
        let result = result.and_then(|summary| {
            ensure!(!cancel.is_cancelled(), "Compaction cancelled");
            ensure!(
                current_source == plan.source
                    && current.key == prepared.key
                    && current.content_revision == prepared.content_revision
                    && active
                        .session
                        .messages
                        .last()
                        .is_some_and(|message| message.id == plan.snapshot_last),
                "Compaction snapshot is stale"
            );
            Ok(summary)
        });
        let commit: Result<()> = async {
            let summary = result?;
            let replacement = vec![Message::user(format!(
                "{}{}{}",
                compaction::SUMMARY_PREFIX,
                summary,
                compaction::SUMMARY_SUFFIX
            ))];
            let mut snapshot = active.session.clone();
            snapshot.context_generation = snapshot.context_generation.saturating_add(1);
            let checkpoint = ContextCheckpoint {
                format_version: 1,
                id: plan.id.clone(),
                generation: snapshot.context_generation,
                covers_through_message_id: plan.covers,
                replacement,
                estimated_context_tokens: 0,
            };
            checkpoint.validate(&snapshot)?;
            snapshot.first_kept = checkpoint.boundary(&snapshot)?;
            snapshot.summary.clear();
            snapshot.checkpoints.push(checkpoint);
            let estimate = model::ContextEstimate::new(&snapshot, selection, provider);
            ensure!(estimate.usage_source() != model::UsageSource::Unknown, "Cannot estimate replacement history");
            let tokens = estimate.tokens();
            if !force {
                ensure!(tokens < plan.revision.tokens(), "Compaction made no effective progress");
                let window = compaction::usable_context_window(&selection.model);
                ensure!(window == 0 || tokens < window, "Compacted context still exceeds the effective window; start a new session or reduce the task");
            }
            snapshot.checkpoints.last_mut().expect("Installed checkpoint").estimated_context_tokens = tokens;
            let notice = &mut snapshot.notices[plan.notice_index].1;
            notice.finished_at = Some(now());
            notice.status = Some("compacted".into());
            notice.text = "Context compacted".into();
            // Persisting is the commit point, using existing private atomic storage.
            active.store.save_cancellable(&snapshot, cancel).await.context("Cannot save compacted context")?;
            active.session = snapshot;
            crate::logging::log(crate::logging::Level::Info, "Compaction completed", json!({"sessionId": plan.session_id, "contextGeneration": active.session.context_generation, "estimatedTokens": tokens}));
            self.changed();
            self.emit_compaction(active, plan.id.clone(), CompactionState::Completed);
            Ok(())
        }.await;
        if let Err(error) = commit {
            let cancelled = cancel.is_cancelled();
            let text = if cancelled {
                "Context compaction cancelled"
            } else {
                "Context compaction failed"
            };
            let notice = &mut active.session.notices[plan.notice_index].1;
            notice.finished_at = Some(now());
            notice.status = Some("compactionError".into());
            notice.text = text.to_owned();
            // Failure notices do not replace the old authoritative context.
            let saved = active.store.save(&active.session).await;
            self.changed();
            self.emit_compaction(
                active,
                plan.id.clone(),
                if cancelled {
                    CompactionState::Cancelled
                } else {
                    CompactionState::Failed {
                        error: model::error_for_user(&error),
                    }
                },
            );
            saved.context("Cannot save compaction failure")?;
            return Err(error);
        }
        if cancel.is_cancelled() {
            bail!("Generation cancelled after compaction commit");
        }
        Ok(())
    }
}
