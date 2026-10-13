//! Prepare immutable snapshots, run a Rig backend without the session lock,
//! then validate and persist before installing the authoritative checkpoint.
#[cfg(test)]
#[path = "remote_compaction_test.rs"]
mod remote_tests;
#[cfg(test)]
#[path = "compaction_test.rs"]
mod tests;

use super::Service;
use crate::{
    core::{
        compaction::{self, ContextCheckpoint, Strategy},
        config::{self, CompactionMode, Config, Selection},
        model,
        session::{Message, item, now},
    },
    protocol::ItemKind,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::json;
use tokio_util::sync::CancellationToken;

struct PreparedCompaction {
    session_id: String,
    generation: u64,
    revision: model::ContextEstimate,
    source: compaction::Source,
    covers: String,
    history: Vec<Message>,
    local: model::CompletionRequest,
    remote: model::CompletionRequest,
    strategy: Strategy,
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
        let plan = {
            let mut data = self.shared.data.lock().await;
            let active = data.as_mut().context("Agent unavailable")?;
            let source = model::context_source(selection, provider);
            if let Some(checkpoint) = active.session.active_checkpoint() {
                checkpoint.validate(&active.session)?;
                ensure!(
                    checkpoint.strategy != Strategy::Remote || checkpoint.source == source,
                    "Native compaction checkpoint is incompatible with this model or account; switch back or rewind before compaction"
                );
            }
            let estimate = model::ContextEstimate::new(&active.session, selection, provider);
            let decision = compaction::decide_with_previous_window(
                &config.compaction,
                &selection.model,
                estimate.tokens(),
                force,
                estimate.previous_window(),
            );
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
            let mut strategy = compaction::strategy(&config.compaction, selection, provider)?;
            if strategy == Strategy::Remote
                && self
                    .shared
                    .remote_compaction_unavailable
                    .lock()
                    .await
                    .contains(&source)
            {
                ensure!(
                    config.compaction.mode != CompactionMode::Remote,
                    "Provider does not support native compaction"
                );
                strategy = Strategy::Local;
            }
            let mut pending = active.session.clone();
            pending.ensure_message_ids();
            let mut history = pending
                .active_checkpoint()
                .map_or_else(Vec::new, |checkpoint| checkpoint.replacement.clone());
            history.extend_from_slice(&pending.messages[pending.first_kept..]);
            let local = model::compaction_request(
                &pending,
                selection,
                provider,
                config
                    .compaction
                    .summary_max_tokens
                    .min(selection.model.max_tokens),
                false,
            );
            let remote = model::compaction_request(
                &pending,
                selection,
                provider,
                selection.model.max_tokens,
                true,
            );
            let mut notice = item(ItemKind::Notice, "Compacting context".into());
            notice.status = Some("compacting".into());
            notice.started_at = Some(now());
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
                    "strategy": strategy, "triggerReason": reason, "phase": phase, "activeTokens": usage,
                    "usageSource": estimate.usage_source(), "usage": estimate.diagnostics(), "threshold": limit,
                    "effectiveContextWindow": selection.model.effective_context_window(),
                    "thresholdSource": if config.compaction.auto_compact_token_limit.is_some() { "config" } else if config.compaction.reserve_tokens.is_some() { "legacyReserve" } else { "model" }
                }),
            );
            self.changed();
            PreparedCompaction {
                session_id: active.session.id.clone(),
                generation: active.session.context_generation,
                source,
                covers: active
                    .session
                    .messages
                    .last()
                    .expect("Nonempty history")
                    .id
                    .clone(),
                history,
                local,
                remote,
                strategy,
                revision: estimate,
                at,
                notice_index: active.session.notices.len() - 1,
            }
        };
        // Includes transport retries and input/output recovery; never holds data lock.
        let result = tokio::time::timeout(std::time::Duration::from_secs(180), async {
            let mut strategy = plan.strategy;
            let mut native = None;
            if strategy == Strategy::Remote {
                let remote = self.retry_model(plan.at, cancel, || async {
                    let mut request = plan.remote.clone();
                    for attempt in 0..=8 {
                        match model::remote_compact(&self.shared.client, provider, request.clone(), config.agent.timeouts(), cancel).await {
                            Err(error) if error.is::<model::InputContextLimit>() && attempt < 8 && !cancel.is_cancelled() => {
                                let before = plan.revision.input_tokens(&request);
                                let trimmed = model::trim_compaction_input(&mut request)?;
                                let trimmed_tokens = before.zip(plan.revision.input_tokens(&request)).map(|(before, after)| before.saturating_sub(after));
                                crate::logging::log(crate::logging::Level::Warn, "Reducing oversized remote compaction input", json!({"attempt": attempt + 1, "trimmedItemCount": trimmed, "estimatedTrimmedTokens": trimmed_tokens}));
                            }
                            result => return result,
                        }
                    }
                    unreachable!("Bounded compaction attempts return")
                }).await;
                match remote {
                    Ok(state) => native = Some(state),
                    Err(error) if error.is::<model::CompactionUnsupported>() && config.compaction.mode == CompactionMode::Auto => {
                        strategy = Strategy::Local;
                        self.shared.remote_compaction_unavailable.lock().await.insert(plan.source.clone());
                        crate::logging::log(crate::logging::Level::Warn, "Remote compaction unavailable; using local summary", json!({"fallbackReason": "capabilityUnsupported", "provider": selection.provider, "model": selection.model.id}));
                    }
                    Err(error) => return Err(error),
                }
            }
            let mut replacement = compaction::retained_users(&plan.history, if strategy == Strategy::Remote { compaction::REMOTE_USER_TOKENS } else { compaction::LOCAL_USER_TOKENS }, strategy == Strategy::Remote);
            match native {
                Some(state) => replacement.push(Message { provider_state: Some(state), finished_at: Some(now()), ..Message::assistant() }),
                None => {
                    let summary = self.retry_model(plan.at, cancel, || model::summarize(&self.shared.client, provider, plan.local.clone(), |request| plan.revision.output_limit(request, selection), config.agent.timeouts(), cancel)).await?;
                    replacement.push(Message::user(format!("{}{}{}", compaction::SUMMARY_PREFIX, summary, compaction::SUMMARY_SUFFIX)));
                }
            }
            Ok((strategy, replacement))
        }).await.context("Compaction exceeded its total time limit").and_then(|result| result);
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Agent unavailable")?;
        // A late response cannot even mark a notice in a different session.
        ensure!(
            active.session.id == plan.session_id
                && active.session.context_generation == plan.generation,
            "Compaction snapshot is stale"
        );
        let current_source = model::context_source(
            &active.selection,
            &active.models.providers[&active.selection.provider],
        );
        let current =
            model::ContextEstimate::new(&active.session, selection, provider).measurement();
        let prepared = plan.revision.measurement();
        let result = result.and_then(|candidate| {
            ensure!(!cancel.is_cancelled(), "Compaction cancelled");
            ensure!(
                current_source == plan.source
                    && current.key == prepared.key
                    && current.content_revision == prepared.content_revision
                    && active
                        .session
                        .messages
                        .last()
                        .is_some_and(|message| message.id == plan.covers),
                "Compaction snapshot is stale"
            );
            Ok(candidate)
        });
        let commit: Result<()> = async {
            let (strategy, replacement) = result?;
            let mut snapshot = active.session.clone();
            snapshot.context_generation = snapshot.context_generation.saturating_add(1);
            let checkpoint = ContextCheckpoint {
                format_version: 1, id: uuid::Uuid::new_v4().to_string(), generation: snapshot.context_generation,
                created_at: now(), strategy, source: plan.source, covers_through_message_id: plan.covers,
                replacement, estimated_context_tokens: 0, reference_context_revision: current.key,
                reference_commit: compaction::REFERENCE_COMMIT.into(),
            };
            checkpoint.validate(&snapshot)?;
            snapshot.first_kept = checkpoint.boundary(&snapshot)?;
            snapshot.summary.clear();
            snapshot.compaction_details = None;
            snapshot.checkpoints.push(checkpoint);
            let estimate = model::ContextEstimate::new(&snapshot, selection, provider);
            ensure!(estimate.usage_source() != model::UsageSource::Unknown, "Cannot estimate replacement history");
            let tokens = estimate.tokens();
            if !force {
                ensure!(tokens < plan.revision.tokens(), "Compaction made no effective progress");
                let window = selection.model.effective_context_window();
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
            crate::logging::log(crate::logging::Level::Info, "Compaction completed", json!({"sessionId": plan.session_id, "contextGeneration": active.session.context_generation, "estimatedTokens": tokens, "strategy": strategy}));
            self.changed();
            Ok(())
        }.await;
        if let Err(error) = commit {
            let notice = &mut active.session.notices[plan.notice_index].1;
            notice.finished_at = Some(now());
            notice.status = Some("compactionError".into());
            notice.text = if cancel.is_cancelled() {
                "Context compaction cancelled"
            } else {
                "Context compaction failed"
            }
            .into();
            // Failure notices do not replace the old authoritative context.
            let saved = active.store.save(&active.session).await;
            self.changed();
            saved.context("Cannot save compaction failure")?;
            return Err(error);
        }
        if cancel.is_cancelled() {
            bail!("Generation cancelled after compaction commit");
        }
        Ok(())
    }
}
