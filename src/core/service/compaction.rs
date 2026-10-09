//! Automatic/manual compaction orchestration; cutting and prompt algorithms live
//! in core::compaction. Only the prepared requests leave the session lock.
#[cfg(test)]
#[path = "compaction_test.rs"]
mod tests;

use super::Service;
use crate::{
    core::{
        compaction,
        config::{self, Config, Selection},
        model,
        session::{item, now},
    },
    protocol::ItemKind,
};
use anyhow::{Context, Result, bail, ensure};
use tokio_util::sync::CancellationToken;

/// An auxiliary request and its model/context ceiling for output-budget retries.
struct SummaryRequest {
    request: model::CompletionRequest,
    output_limit: u64,
}

impl SummaryRequest {
    fn new(
        request: model::CompletionRequest,
        estimate: &model::ContextEstimate,
        selection: &Selection,
    ) -> Self {
        Self {
            output_limit: estimate.output_limit(&request, selection),
            request,
        }
    }
}

/// One prepared compaction: the summary requests to run and what to persist.
struct CompactionPlan {
    history: Option<SummaryRequest>,
    turn_prefix: Option<SummaryRequest>,
    initial_history: String,
    first_kept: usize,
    files: compaction::FileOperations,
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
        if !force && !config.compaction.enabled {
            return Ok(());
        }
        let plan = {
            let mut data = self.shared.data.lock().await;
            let active = data.as_mut().context("Agent unavailable")?;
            let estimate = model::ContextEstimate::new(&active.session, selection, provider);
            let threshold = selection
                .model
                .context_window
                .saturating_sub(config.compaction.reserve_tokens);
            if !force && (selection.model.context_window == 0 || estimate.tokens() <= threshold) {
                return Ok(());
            }
            // pi cuts at the closest user/assistant message at or after the
            // message that exceeded the recent-token budget, splitting a long
            // user-message span instead of keeping it whole.
            let cut =
                compaction::find_cut_point(&active.session, config.compaction.keep_recent_tokens);
            if cut.first_kept <= active.session.first_kept {
                ensure!(!force, "No conversation to compact");
                return Ok(());
            }
            let first_kept = active.session.first_kept;
            let history_end = cut.turn_start.unwrap_or(cut.first_kept);
            let history_messages = &active.session.messages[first_kept..history_end];
            let turn_prefix_messages = cut
                .turn_start
                .map(|start| &active.session.messages[start..cut.first_kept]);
            let previous = active.session.summary.clone();
            let history = (!history_messages.is_empty()).then(|| {
                let conversation = compaction::serialize_conversation(history_messages);
                let prompt = if previous.is_empty() {
                    compaction::initial_summary_prompt(&conversation)
                } else {
                    compaction::update_summary_prompt(&previous, &conversation)
                };
                SummaryRequest::new(
                    model::summarization_request(
                        selection,
                        provider,
                        compaction::SUMMARY_SYSTEM_PROMPT,
                        prompt,
                        compaction::summary_max_tokens(
                            config.compaction.reserve_tokens,
                            selection.model.max_tokens,
                        ),
                    ),
                    &estimate,
                    selection,
                )
            });
            let initial_history = if previous.is_empty() {
                compaction::NO_PRIOR_HISTORY.to_owned()
            } else {
                previous
            };
            let turn_prefix = turn_prefix_messages.map(|messages| {
                SummaryRequest::new(
                    model::summarization_request(
                        selection,
                        provider,
                        compaction::SUMMARY_SYSTEM_PROMPT,
                        compaction::turn_prefix_prompt(&compaction::serialize_conversation(
                            messages,
                        )),
                        compaction::turn_prefix_max_tokens(
                            config.compaction.reserve_tokens,
                            selection.model.max_tokens,
                        ),
                    ),
                    &estimate,
                    selection,
                )
            });
            let mut files = compaction::FileOperations::from_details(
                active.session.compaction_details.as_ref(),
            );
            files.extract(history_messages);
            if let Some(messages) = turn_prefix_messages {
                files.extract(messages);
            }
            let mut notice = item(ItemKind::Notice, "Compacting context".into());
            notice.status = Some("compacting".into());
            notice.started_at = Some(now());
            let at = active.session.messages.len();
            active.session.notices.push((at, notice));
            active.session.select(&active.selection);
            active
                .store
                .save(&active.session)
                .await
                .context("Cannot save session before compacting context")?;
            self.changed();
            CompactionPlan {
                history,
                turn_prefix,
                initial_history,
                first_kept: cut.first_kept,
                files,
                notice_index: active.session.notices.len() - 1,
                at,
            }
        };
        let timeouts = config.agent.timeouts();
        let result: Result<String> = async {
            let mut summary = plan.initial_history;
            if let Some(request) = plan.history {
                summary = self
                    .retry_model(plan.at, cancel, || {
                        model::summarize(
                            &self.shared.client,
                            provider,
                            request.request.clone(),
                            request.output_limit,
                            timeouts,
                            cancel,
                        )
                    })
                    .await?;
            }
            if let Some(request) = plan.turn_prefix {
                let turn_prefix = self
                    .retry_model(plan.at, cancel, || {
                        model::summarize(
                            &self.shared.client,
                            provider,
                            request.request.clone(),
                            request.output_limit,
                            timeouts,
                            cancel,
                        )
                    })
                    .await?;
                summary = compaction::merge_split_summary(&summary, &turn_prefix);
            }
            Ok(summary)
        }
        .await;
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Agent unavailable")?;
        let notice = &mut active.session.notices[plan.notice_index].1;
        notice.finished_at = Some(now());
        match result {
            Ok(summary) if !cancel.is_cancelled() => {
                let details = plan.files.lists();
                active.session.summary =
                    format!("{summary}{}", compaction::format_file_operations(&details));
                active.session.first_kept = plan.first_kept;
                active.session.compaction_details = Some(details);
                notice.status = Some("compacted".into());
                notice.text = "Context compacted".into();
                // Old image payloads are no longer model context; retain text but free attachment memory.
                for message in &mut active.session.messages[..plan.first_kept] {
                    message.images.clear();
                }
            }
            result => {
                notice.status = Some("compactionError".into());
                notice.text = if cancel.is_cancelled() {
                    "Context compaction cancelled"
                } else {
                    "Context compaction failed"
                }
                .into();
                self.changed();
                result?;
                bail!("Compaction cancelled");
            }
        }
        active.session.select(&active.selection);
        active
            .store
            .save(&active.session)
            .await
            .context("Cannot save compacted context")?;
        self.changed();
        Ok(())
    }
}
