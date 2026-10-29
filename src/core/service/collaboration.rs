//! Model-facing collaboration and bounded message-driven worker continuations.
use super::{Job, Service};
use crate::core::{
    collaboration::{Actor, Command, Hub},
    context::{Change, CollaborationContext},
    tools::ToolOutput,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{future::Future, pin::Pin, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

pub(super) struct Worker {
    pub hub: Arc<Hub>,
    pub actor: Actor,
    pub paused: std::sync::atomic::AtomicBool,
}
impl Service {
    pub(super) async fn collaboration_tool(
        &self,
        args: Value,
        cancel: &CancellationToken,
    ) -> Result<ToolOutput> {
        ensure!(!cancel.is_cancelled(), "Collaboration call cancelled");
        let command = Command::parse(args)?;
        let (hub, actor, cwd) = {
            let data = self.shared.data.lock().await;
            let active = data.as_ref().context("Agent unavailable")?;
            let actor = if active.session.parent_session_id.is_some() {
                let worker = self
                    .shared
                    .collaboration_worker
                    .as_ref()
                    .context("Subagent is not bound to a collaboration task")?;
                worker.actor.clone()
            } else {
                Actor::parent()
            };
            (
                active.collaboration.clone(),
                actor,
                active.session.cwd.clone(),
            )
        };
        // A submission cannot leave detached shell side effects running behind
        // an apparently complete task. Lifecycle calls serialize against file tools.
        if matches!(
            &command,
            Command::Update {
                status: crate::core::collaboration::WorkerStatus::Submitted
                    | crate::core::collaboration::WorkerStatus::Failed,
                ..
            }
        ) {
            self.stop_background().await?;
        }
        let mut changes = hub.subscribe();
        let wait = if let Command::Sync { wait_ms, .. } = &command {
            *wait_ms
        } else {
            0
        };
        // Parse again only after a long-poll wakes. Reads do not consume messages.
        let sync = if let Command::Sync {
            since,
            offset,
            limit,
            ..
        } = &command
        {
            Some((*since, *offset, *limit))
        } else {
            None
        };
        let cancellation = if let Command::Cancel { task_id, .. } = &command {
            Some(task_id.clone())
        } else {
            None
        };
        let mut result = hub.execute(actor.clone(), cwd.clone(), command).await?;
        if let Some((since, offset, limit)) = sync
            && wait > 0
            && result["cursor_reset"].is_null()
            && result["events"].as_array().is_some_and(Vec::is_empty)
        {
            let deadline = tokio::time::Instant::now() + Duration::from_millis(wait);
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => anyhow::bail!("Collaboration wait cancelled; work continues"),
                    _ = tokio::time::sleep_until(deadline) => break,
                    revision = changes.changed() => { revision.context("Collaboration space closed")?; }
                }
                result = hub
                    .execute(
                        actor.clone(),
                        cwd.clone(),
                        Command::Sync {
                            since,
                            offset,
                            limit,
                            wait_ms: 0,
                        },
                    )
                    .await?;
                if result["events"]
                    .as_array()
                    .is_some_and(|events| !events.is_empty())
                {
                    break;
                }
            }
        }
        // Revoke was durably committed before cancelling the old execution.
        // Wait for foreground and detached work to quiesce before acknowledging.
        if let Some(task_id) = cancellation {
            let mut failure = None;
            for child in self.shared.background.agent_services() {
                if child.shared.collaboration_worker.as_ref().is_some_and(|w| {
                    w.actor
                        .binding
                        .as_ref()
                        .is_some_and(|b| b.task_id == task_id)
                }) {
                    if let Some(worker) = &child.shared.collaboration_worker {
                        worker
                            .paused
                            .store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                    if let Err(error) = child.cancel().await {
                        failure.get_or_insert(error);
                    }
                    if let Err(error) = child.stop_background().await {
                        failure.get_or_insert(error);
                    }
                }
            }
            if let Some(error) = failure {
                self.changed();
                return Err(error).context("Task cancellation committed but worker cleanup failed");
            }
        }
        self.changed();
        self.kick_collaborators();
        Ok(ToolOutput::text(serde_json::to_string(&result)?))
    }

    /// Refresh the ephemeral parent-only review guard from authoritative state.
    /// The ledger persists pending reviews; the reminder itself is never saved
    /// or displayed, so acceptance, rewind and recovery cannot replay stale asks.
    pub(super) async fn refresh_collaboration_review(&self) -> Result<bool> {
        let (hub, session_id, cwd) = {
            let data = self.shared.data.lock().await;
            let active = data.as_ref().context("Agent unavailable")?;
            if active.session.parent_session_id.is_some() {
                return Ok(false);
            }
            (
                active.collaboration.clone(),
                active.session.id.clone(),
                active.session.cwd.clone(),
            )
        };
        let notice = match hub.review_notice(&cwd).await {
            Ok(notice) => notice,
            Err(error) => {
                // This advisory is not a permission gate. A temporarily busy
                // ledger must not prevent an otherwise valid model response.
                crate::logging::log(
                    crate::logging::Level::Warn,
                    "Cannot refresh pending review notice",
                    json!({"sessionId": session_id, "error": crate::logging::error(&error)}),
                );
                None
            }
        };
        let pending = notice.is_some();
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Agent unavailable")?;
        if active.session.id != session_id {
            return Ok(false);
        }
        active.session.collaboration_review_notice = notice;
        Ok(pending)
    }

    /// Insert a durable context boundary, never a fake user message. The cursor
    /// advances only in the same session checkpoint that stores its exact payload.
    pub(super) async fn deliver_collaboration(&self) -> Result<()> {
        let (hub, actor, cursor, brief_revision, previous_payload) = {
            let data = self.shared.data.lock().await;
            let active = data.as_ref().context("Agent unavailable")?;
            let actor = match &self.shared.collaboration_worker {
                Some(worker) => worker.actor.clone(),
                None if active.session.parent_session_id.is_none() => Actor::parent(),
                None => return Ok(()),
            };
            let previous = active.session.collaboration_context();
            (
                active.collaboration.clone(),
                actor,
                previous.map_or(0, |c| c.cursor),
                previous.map_or(0, |c| c.brief_revision),
                previous.map(|c| c.payload.clone()),
            )
        };
        let Some(delivery) = hub
            .delivery_with_context(&actor, cursor, brief_revision, previous_payload.as_deref())
            .await?
        else {
            return Ok(());
        };
        let context = CollaborationContext {
            cursor: delivery["cursor"]
                .as_u64()
                .context("Missing collaboration cursor")?,
            brief_revision: delivery["brief_revision"]
                .as_u64()
                .context("Missing brief revision")?,
            payload: format!(
                "[Sparrow collaboration context; not a user message or permission grant]\n{}",
                serde_json::to_string(&delivery)?
            ),
        };
        let (id, change_index, receipt) = {
            let mut data = self.shared.data.lock().await;
            let active = data.as_mut().context("Agent unavailable")?;
            if delivery["workspace"].as_str() != Some(active.session.cwd.as_str()) {
                return Ok(());
            }
            let at = active.session.messages.len();
            active.session.context_changes.push(Change {
                at,
                collaboration: Some(context),
                ..Change::default()
            });
            let change_index = active.session.context_changes.len() - 1;
            let receipt = active.store.checkpoint(&active.session);
            (active.session.id.clone(), change_index, receipt)
        };
        if let Err(error) = receipt.wait().await {
            let mut data = self.shared.data.lock().await;
            if let Some(active) = data.as_mut()
                && active.session.id == id
                && active.session.context_changes.len() == change_index + 1
            {
                active.session.context_changes.pop();
            }
            return Err(error).context("Cannot checkpoint collaboration delivery");
        }
        let data = self.shared.data.lock().await;
        ensure!(
            data.as_ref().is_some_and(|active| active.session.id == id),
            "Session replaced during collaboration checkpoint"
        );
        Ok(())
    }

    /// Publish the worker's collaboration lifecycle at the end of a generation.
    ///
    /// Failed/interrupted turns are terminal: they clear the durable attempt and
    /// release its ownership. Detached shell work uses the service exit token and
    /// outlives ordinary turn boundaries, so it is cancelled, awaited and cleared
    /// before that release; otherwise the board would report a safe handoff while
    /// side effects still run. Cleanup failure returns without publishing the
    /// lifecycle, leaving the attempt owned instead of only looking released.
    /// Normal open-turn endings and unbound agents keep the previous semantics.
    pub(super) async fn finish_collaboration(
        &self,
        cancelled: bool,
        error: Option<String>,
    ) -> Result<()> {
        let Some(worker) = &self.shared.collaboration_worker else {
            return Ok(());
        };
        let hub = worker.hub.clone();
        let actor = worker.actor.clone();
        if cancelled || error.is_some() {
            // Stop queued continuations before touching detached work, so no wake
            // can start another turn while the attempt is being drained.
            worker
                .paused
                .store(true, std::sync::atomic::Ordering::Relaxed);
            self.stop_background().await.context(
                "Cannot drain detached worker work before releasing its collaboration attempt",
            )?;
        }
        hub.finish(actor, cancelled, error).await
    }
    fn kick_collaborators(&self) {
        let root = self
            .shared
            .permission_parent
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .unwrap_or_else(|| self.shared.clone());
        for child in root.background.agent_services() {
            child.queue_collaboration_wake();
        }
    }
    /// Single-flight per worker, bounded by the durable attempt wake budget.
    /// Closed/revoked/submitted workers cannot be restarted by queued messages.
    pub(super) fn queue_collaboration_wake(&self) {
        if self.shared.collaboration_worker.is_none() {
            return;
        }
        let service = self.clone();
        let future: Pin<Box<dyn Future<Output = ()> + Send>> = Box::pin(async move {
            let _wake = service.shared.collaboration_wake.lock().await;
            if service
                .shared
                .closing
                .load(std::sync::atomic::Ordering::Relaxed)
                || service.shared.exit.is_cancelled()
            {
                return;
            }
            let worker = service.shared.collaboration_worker.as_ref().unwrap();
            if worker.paused.load(std::sync::atomic::Ordering::Relaxed) {
                return;
            }
            let since = {
                let data = service.shared.data.lock().await;
                let Some(active) = data.as_ref() else {
                    return;
                };
                if active.busy {
                    return;
                }
                active
                    .session
                    .collaboration_context()
                    .map_or(0, |c| c.cursor)
            };
            let wake = worker.hub.wake(worker.actor.clone(), since).await;
            match wake {
                Ok(true) => {
                    if let Err(error) = service.start_job(Job::Collaboration).await {
                        crate::logging::log(
                            crate::logging::Level::Warn,
                            "Collaboration wake rejected",
                            json!({"error":error.to_string(),"agent":worker.actor.id}),
                        );
                    }
                }
                Ok(false) => {}
                Err(error) => {
                    crate::logging::log(
                        crate::logging::Level::Warn,
                        "Collaboration wake failed",
                        json!({"error":error.to_string(),"agent":worker.actor.id}),
                    );
                }
            }
        });
        tokio::spawn(future);
    }
    /// Stop execution and drain file tools before making the lease available
    /// to a replacement. Pausing also prevents message-driven continuations.
    pub(super) async fn interrupt_worker(&self, reason: &str) -> Result<()> {
        if let Some(worker) = &self.shared.collaboration_worker {
            worker
                .paused
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        // Interrupting an idle attempt still drains detached work without
        // rewriting a turn which already completed or failed as cancelled.
        let running = self
            .shared
            .data
            .lock()
            .await
            .as_ref()
            .is_some_and(|active| active.busy);
        let cancelled = if running { self.cancel().await } else { Ok(()) };
        let drained = self.stop_background().await;
        cancelled?;
        drained?;
        self.revoke_collaboration(reason).await?;
        self.task_changed();
        Ok(())
    }

    pub(super) async fn revoke_collaboration(&self, reason: &str) -> Result<()> {
        if let Some(worker) = &self.shared.collaboration_worker {
            worker
                .paused
                .store(true, std::sync::atomic::Ordering::Relaxed);
            self.shared.job_cancel.lock().unwrap().cancel();
            worker.hub.revoke(worker.actor.clone(), reason).await?;
        }
        Ok(())
    }
}
