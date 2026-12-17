//! Foreground generation job lifecycle, cancellation, and conversation rewind.
use super::*;

pub(super) enum Job {
    Prompt(Prompt),
    Compact,
}

/// How the foreground job ended. Transports end a turn from this value, not
/// from the advisory event broadcast, so a slow receiver cannot lose it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TurnOutcome {
    pub cancelled: bool,
    pub error: Option<String>,
}

/// Progress of the foreground job slot. `Finished` stays observable after the
/// job is gone, so a subscriber that connects late still sees the outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum JobState {
    Idle,
    Running,
    Finished(TurnOutcome),
}

pub(super) struct JobSlot {
    pub cancel: CancellationToken,
    pub handle: Option<tokio::task::JoinHandle<()>>,
    pub state: watch::Receiver<JobState>,
}

impl Default for JobSlot {
    fn default() -> Self {
        Self {
            cancel: CancellationToken::new(),
            handle: None,
            state: watch::channel(JobState::Idle).1,
        }
    }
}

struct PreparedTurn {
    manual_compaction: bool,
    first_prompt: bool,
    worktree_input: Option<Prompt>,
    message: Option<Message>,
}

struct TurnRollback {
    previous_input: Option<String>,
    previous_images: Vec<crate::protocol::UserImage>,
    messages_before: usize,
    runtime_context_before: Vec<crate::core::RuntimeContextNotice>,
    initial_mcp_catalog_before: Vec<mcp::PromptServer>,
    initial_skills_before: Vec<skills::PromptSkill>,
    initial_tools_before: Option<Vec<registry::Declaration>>,
    context_changes_before: usize,
    had_worktree_notice: bool,
}

impl TurnRollback {
    fn capture(active: &Active) -> Self {
        Self {
            previous_input: active.session.restored_input.clone(),
            previous_images: active.session.restored_images.clone(),
            messages_before: active.session.messages.len(),
            runtime_context_before: active.session.runtime_context.clone(),
            initial_mcp_catalog_before: active.session.initial_mcp_catalog.clone(),
            initial_skills_before: active.session.initial_skills.clone(),
            initial_tools_before: active.session.initial_tools.clone(),
            context_changes_before: active.session.context_changes.len(),
            had_worktree_notice: false,
        }
    }

    fn restore(self, session: &mut Session) {
        session.messages.truncate(self.messages_before);
        session.runtime_context = self.runtime_context_before;
        session.initial_mcp_catalog = self.initial_mcp_catalog_before;
        session.initial_skills = self.initial_skills_before;
        session.initial_tools = self.initial_tools_before;
        session
            .context_changes
            .truncate(self.context_changes_before);
        if self.had_worktree_notice {
            session.notices.pop();
            session.worktree_attempt = None;
        }
        session.restored_input = self.previous_input;
        session.restored_images = self.previous_images;
    }
}

/// A dropped generation future must never leave a live session marked busy.
/// A separate recovery task survives abort/unwind of the generation itself.
struct JobCompletionGuard {
    recovery: Option<(Service, watch::Sender<JobState>)>,
}

impl JobCompletionGuard {
    fn new(service: Service, done: watch::Sender<JobState>) -> Self {
        Self {
            recovery: Some((service, done)),
        }
    }

    fn disarm(&mut self) {
        self.recovery = None;
    }
}

impl Drop for JobCompletionGuard {
    fn drop(&mut self) {
        let Some((service, done)) = self.recovery.take() else {
            return;
        };
        // Drop runs after the generation's held locks and nested futures have
        // unwound. Do not block that unwind on asynchronous recovery.
        tokio::spawn(async move {
            service
                .shared
                .job_cancel
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .cancel();
            let error = "Generation task terminated unexpectedly; partial results retained";
            service.clear_generation_permission().await;
            let mut data = service.shared.data.lock().await;
            let snapshot = if let Some(active) = data.as_mut() {
                let finished = now();
                mark_unended_messages(&mut active.session, finished);
                repair_calls(&mut active.session, finished);
                Some((active.store.clone(), active.session.clone()))
            } else {
                None
            };
            drop(data);
            if let Some((store, session)) = snapshot {
                let saved = store.save(&session).await;
                if let Err(failure) = saved {
                    log(
                        Level::Warn,
                        "Generation recovery cleanup failed",
                        json!({"error":logging::error(&failure)}),
                    );
                }
            }
            let mut data = service.shared.data.lock().await;
            let outcome = match data.as_mut() {
                Some(active) => {
                    active.error = Some(error.into());
                    active.busy = false;
                    TurnOutcome {
                        cancelled: false,
                        error: active.error.clone(),
                    }
                }
                // The session was replaced or closed; there is nothing to fail.
                None => TurnOutcome {
                    cancelled: true,
                    error: None,
                },
            };
            drop(data);
            done.send_replace(JobState::Finished(outcome));
            service.task_changed();
            log(Level::Warn, "Generation lifecycle interrupted", json!({}));
        });
    }
}

impl Service {
    /// Foreground-only cancellation, used when steering into a replacement turn.
    pub async fn cancel_prompt(&self) -> Result<()> {
        self.cancel().await
    }

    /// Explicit aborts cancel generation.
    pub(crate) async fn abort_prompt(&self) -> Result<()> {
        self.cancel().await
    }

    pub(super) async fn start_job(&self, job: Job) -> Result<()> {
        let mut data = self.shared.data.lock().await;
        ensure!(
            !self.shared.closing.load(Ordering::Relaxed),
            "Core is shutting down"
        );
        let active = data.as_mut().context("Initialize the agent first")?;
        ensure!(!active.busy, "Wait for the active operation to finish");
        ensure!(
            active.directory_error.is_none(),
            "Working directory is unavailable; restore it or start a new session"
        );
        let prepared = prepare_job_turn(active, job).await?;
        let worktree_input = prepared
            .worktree_input
            .as_ref()
            .map(|prompt| prompt.text.clone());
        let manual_compaction = prepared.manual_compaction;
        self.commit_job_start(active, prepared).await?;
        // Closing can race the awaited prompt checkpoint. Do not reset the
        // cancellation token and launch orphan work after a task was closed.
        ensure!(
            !self.shared.closing.load(Ordering::Relaxed),
            "Core is shutting down"
        );
        {
            let mut job_cancel = self
                .shared
                .job_cancel
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            active.busy = true;
            active.error = None;
            active.job.cancel = self.shared.exit.child_token();
            *job_cancel = active.job.cancel.clone();
        }
        let (done, state) = watch::channel(JobState::Running);
        active.job.state = state;
        let job = self.spawn_generation_job(active, worktree_input, manual_compaction, done);
        active.job.handle = Some(job);
        self.changed();
        Ok(())
    }

    async fn commit_job_start(&self, active: &mut Active, prepared: PreparedTurn) -> Result<()> {
        // Keep the current mode and tool catalog ahead of a prompt. Before any
        // conversation exists, catalog changes update the initial baseline;
        // later changes append at this boundary before the new user message.
        let mut rollback = TurnRollback::capture(active);
        active.sync_runtime_context();
        if prepared.worktree_input.is_none()
            && let Err(error) = sync_model_context(&mut active.session, &active.config, &active.mcp)
        {
            active.session.runtime_context = rollback.runtime_context_before;
            return Err(error);
        }
        if !prepared.manual_compaction {
            active.session.restored_input = None;
            active.session.restored_images.clear();
        }
        if let Some(ref prompt) = prepared.worktree_input {
            crate::core::images::ensure_assets(&self.shared.home, &prompt.attachments);
            let mut notice = item(ItemKind::Notice, "Creating worktree".into());
            notice.status = Some("creatingWorktree".into());
            notice.started_at = Some(now());
            let notice_index = active.session.notices.len();
            active
                .session
                .notices
                .push((active.session.messages.len(), notice));
            active.session.worktree_attempt = Some(super::super::session::WorktreeAttempt {
                input: prompt.text.clone(),
                display_text: prompt.display_text.clone(),
                attachments: prompt.attachments.clone(),
                original_cwd: active.session.cwd.clone(),
                notice_index,
                ..Default::default()
            });
            rollback.had_worktree_notice = true;
        } else if let Some(message) = prepared.message {
            crate::core::images::ensure_assets(&self.shared.home, &message.images);
            active.session.messages.push(message);
        }
        active.session.select(&active.selection);
        if let Err(error) = active.store.save(&active.session).await {
            rollback.restore(&mut active.session);
            return Err(error).context("Cannot save session before starting generation");
        }
        if prepared.first_prompt && prepared.worktree_input.is_none() {
            // The title only needs the first user message, so it starts with the turn.
            self.schedule_title(active).await;
        }
        if !prepared.manual_compaction && prepared.worktree_input.is_none() {
            let index = active.session.messages.len() - 1;
            self.emit_message(index, &active.session.messages[index]);
        }
        Ok(())
    }

    fn spawn_generation_job(
        &self,
        active: &Active,
        worktree_input: Option<String>,
        manual_compaction: bool,
        done: watch::Sender<JobState>,
    ) -> tokio::task::JoinHandle<()> {
        let selection = active.selection.clone();
        let session_id = active.session.id.clone();
        let service = self.clone();
        let cancel = active.job.cancel.clone();
        let trace = json!({
            "sessionId": session_id,
            "generationId": uuid::Uuid::new_v4().to_string(),
        });
        // Construct before spawn so aborting an unpolled future also recovers.
        let mut completion_guard = JobCompletionGuard::new(service.clone(), done.clone());
        tokio::spawn(
            self.shared
                .processes
                .clone()
                .scope(logging::scope(trace, async move {
                    let started = Instant::now();
                    let started_at = now();
                    use futures_util::FutureExt;
                    log(
                        Level::Info,
                        "Generation started",
                        json!({
                            "provider": selection.provider,
                            "model": selection.model.id,
                            "thinking": selection.thinking,
                            "manualCompaction": manual_compaction,
                        }),
                    );
                    let result = std::panic::AssertUnwindSafe(async {
                        if let Some(input) = worktree_input {
                            service.create_worktree(&input, &cancel).await?;
                        }
                        service.run_job(selection, manual_compaction, &cancel).await
                    })
                    .catch_unwind()
                    .await
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("Generation task panicked")));
                    let failure_stage = service
                        .finalize_generation_job(
                            &session_id,
                            manual_compaction,
                            started_at,
                            &cancel,
                            &result,
                            &done,
                        )
                        .await;
                    completion_guard.disarm();
                    service.task_changed();
                    log(
                        Level::Info,
                        "Generation finished",
                        json!({
                            "durationMs": started.elapsed().as_millis(),
                            "cancelled": cancel.is_cancelled(),
                            "manualCompaction": manual_compaction,
                            "outcome": if cancel.is_cancelled() {
                                "cancelled"
                            } else if failure_stage.is_some() {
                                "failed"
                            } else {
                                "succeeded"
                            },
                            "failureStage": failure_stage,
                        }),
                    );
                })),
        )
    }

    async fn finalize_generation_job(
        &self,
        session_id: &str,
        manual_compaction: bool,
        started_at: u64,
        cancel: &CancellationToken,
        result: &Result<()>,
        done: &watch::Sender<JobState>,
    ) -> Option<&'static str> {
        let mut failure_stage = result.as_ref().err().map(|_| "run");
        let mut data = self.shared.data.lock().await;
        if let Some(active) = data.as_mut() {
            let worktree_failed = active.session.worktree_attempt.is_some();
            if worktree_failed {
                self.fail_worktree(active, result, cancel.is_cancelled());
            }
            if let Err(error) = result
                && !cancel.is_cancelled()
                && !worktree_failed
            {
                log(
                    Level::Warn,
                    "Generation failed",
                    json!({"error": model::error_for_log(error)}),
                );
                active.error = Some(model::error_for_user(error));
            }
            let finished_at = now();
            self.mark_interrupted_items(
                active,
                manual_compaction,
                worktree_failed,
                started_at,
                finished_at,
                result.is_ok() && !cancel.is_cancelled(),
            );
            active.session.select(&active.selection);
            let final_save = (!self.shared.exit.is_cancelled())
                .then(|| active.store.checkpoint(&active.session));
            drop(data);
            if let Some(receipt) = final_save
                && let Err(error) = receipt.wait().await
            {
                failure_stage = Some("persistence");
                log(
                    Level::Warn,
                    "Generation final checkpoint failed",
                    json!({"error": logging::error(&error)}),
                );
                if let Some(active) = self.shared.data.lock().await.as_mut()
                    && active.session.id == session_id
                {
                    active.error = Some(format!("Cannot save session: {error}"));
                }
            }
        } else {
            drop(data);
        }
        self.clear_generation_permission().await;
        {
            let mut data = self.shared.data.lock().await;
            let outcome = match data.as_mut() {
                Some(active) => {
                    active.busy = false;
                    TurnOutcome {
                        cancelled: cancel.is_cancelled(),
                        error: active.error.clone(),
                    }
                }
                None => TurnOutcome {
                    cancelled: true,
                    error: None,
                },
            };
            // Publish under the session lock: a watcher that sees the outcome
            // also sees the final transcript it should reconcile against.
            let _ = done.send(JobState::Finished(outcome));
        }
        failure_stage
    }

    fn mark_interrupted_items(
        &self,
        active: &mut Active,
        manual_compaction: bool,
        worktree_failed: bool,
        started_at: u64,
        finished_at: u64,
        succeeded: bool,
    ) {
        for (_, notice) in &mut active.retry_notices {
            if notice.status.as_deref() == Some("retrying") {
                notice.status = Some("retryError".into());
                notice.finished_at = Some(finished_at);
            }
        }
        // A failure before creating an assistant message still has an end time.
        if !manual_compaction
            && !worktree_failed
            && active
                .session
                .messages
                .last()
                .is_some_and(|message| message.role == "user")
            && let Some(message) = active.session.messages.last_mut()
        {
            message.finished_at = Some(finished_at);
        }
        mark_unended_messages(&mut active.session, finished_at);
        repair_calls(&mut active.session, finished_at);
        // A mode change during the final stream with no following tool
        // call still needs a model-visible notice at the end of the turn.
        active.sync_runtime_context();
        for (_, notice) in &mut active.session.notices {
            if notice.status.as_deref() == Some("compacting") {
                notice.status = Some("compactionError".into());
                notice.text = "Context compaction interrupted".into();
                notice.finished_at = Some(finished_at);
            }
        }
        let interrupted: Vec<String> = active
            .compactions
            .iter()
            .filter(|(_, state)| matches!(state, CompactionState::Started))
            .map(|(id, _)| id.clone())
            .collect();
        for id in interrupted {
            self.emit_compaction(
                active,
                id,
                CompactionState::Failed {
                    error: "Context compaction interrupted".into(),
                },
            );
        }
        if !manual_compaction && succeeded {
            let mut worked = item(ItemKind::Notice, "Worked for".into());
            worked.status = Some("worked".into());
            worked.started_at = Some(started_at);
            worked.finished_at = Some(finished_at.max(started_at));
            active
                .session
                .notices
                .push((active.session.messages.len(), worked));
        }
    }

    pub(super) async fn cancel(&self) -> Result<()> {
        // Signal immediately, even while the job holds the session lock to save a checkpoint.
        self.shared
            .job_cancel
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancel();
        let mut state = {
            let mut data = self.shared.data.lock().await;
            let active = data.as_mut().context("Initialize the agent first")?;
            active.job.cancel.cancel();
            active.permissions.pending = None;
            active.job.state.clone()
        };
        // Keep the join handle owned by core while waiting. Dropping an HTTP/UI
        // cancellation future must not detach the task before shutdown can await it.
        let _ = state
            .wait_for(|state| !matches!(state, JobState::Running))
            .await;
        let job = self
            .shared
            .data
            .lock()
            .await
            .as_mut()
            .context("Agent unavailable")?
            .job
            .handle
            .take();
        if let Some(job) = job {
            job.await.context("Generation task failed")?;
        }
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Agent unavailable")?;
        active.session.select(&active.selection);
        if !self.shared.exit.is_cancelled() {
            active.store.save(&active.session).await?;
        }
        self.changed();
        Ok(())
    }

    /// Drop the conversation from one user message onward: the record rewinds
    /// to before it. Workspace and file state are left untouched, and the
    /// rollback is persisted immediately so it cannot be undone by a restart.
    pub(super) async fn rewind(&self, user: usize) -> Result<()> {
        let busy = {
            let data = self.shared.data.lock().await;
            let active = data.as_ref().context("Initialize the agent first")?;
            ensure!(
                active.session.worktree_attempt.is_none(),
                "Wait for worktree creation to finish"
            );
            // Reject an invalid target before cancellation can interrupt tools
            // or persist repairs to an otherwise unchanged conversation.
            ensure!(
                active
                    .session
                    .messages
                    .iter()
                    .filter(|message| message.role == "user")
                    .nth(user)
                    .is_some(),
                "Message not found"
            );
            active.busy
        };
        if busy {
            // The running turn is exactly what the rewind removes, so it is
            // cancelled first and its repairs are discarded with the rest.
            self.cancel().await?;
        }
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Agent unavailable")?;
        let cut = active
            .session
            .messages
            .iter()
            .enumerate()
            .filter(|(_, message)| message.role == "user")
            .nth(user)
            .map(|(index, _)| index)
            .context("Message not found")?;
        let previous = active.session.clone();
        active.session.rewind_to(cut);
        // Keep reloaded skills live across rewind without rewriting history.
        active.session.sync_skills(active.skills.prompt_catalog());
        active.retry_notices.clear();
        active.compactions.clear();
        active.permissions.pending = None;
        active.error = None;
        if let Err(error) = active.store.save_rewound(&active.session).await {
            active.session = previous;
            return Err(error).context("Cannot save rewound session");
        }
        self.changed();
        Ok(())
    }
}

async fn prepare_job_turn(active: &mut Active, job: Job) -> Result<PreparedTurn> {
    let manual_compaction = matches!(job, Job::Compact);
    let first_prompt =
        matches!(job, Job::Prompt(_)) && !active.session.messages.iter().any(|m| m.role == "user");
    let worktree_input = match &job {
        Job::Prompt(prompt) => match worktree::requirement(&prompt.text) {
            Some(requirement) => {
                ensure!(
                    !requirement.trim().is_empty(),
                    "Missing requirement description after /worktree"
                );
                Some(prompt.clone())
            }
            None => None,
        },
        Job::Compact => None,
    };
    if worktree_input.is_none() {
        worktree::available(
            Path::new(&active.session.cwd),
            active.session.worktree_identity.as_deref(),
        )
        .await?;
        if active.session.worktree_identity.is_some() {
            let branch =
                worktree::branch(Path::new(&active.session.cwd), &CancellationToken::new()).await?;
            active
                .session
                .sync_workspace(active.session.cwd.clone(), Some(branch));
        }
    }
    let message = match job {
        Job::Prompt(prompt) => {
            ensure!(
                !prompt.text.trim().is_empty() || !prompt.attachments.is_empty(),
                "Prompt text is empty"
            );
            if worktree_input.is_some() {
                None
            } else {
                // Skills load their instructions and prompt templates expand
                // before their text enters the agent. A skill nobody
                // installed still reaches the model, told that it is missing.
                let expanded = match active.skills.expand(&prompt.text) {
                    Some(body) => Some(body),
                    None => prompts::expand(&active.prompts, &prompt.text),
                };
                let body = expanded.as_deref().unwrap_or(&prompt.text);
                ensure!(
                    !body.trim().is_empty() || !prompt.attachments.is_empty(),
                    "Prompt expands to empty text"
                );
                let mut message = Message::user(body.to_owned());
                message.images = prompt.attachments;
                if let Some(display_text) = prompt.display_text {
                    message.display_text = Some(display_text);
                } else if expanded.is_some() {
                    message.display_text = Some(prompt.text);
                }
                Some(message)
            }
        }
        Job::Compact => {
            ensure!(
                !active.session.messages.is_empty(),
                "No conversation to compact"
            );
            None
        }
    };
    Ok(PreparedTurn {
        manual_compaction,
        first_prompt,
        worktree_input,
        message,
    })
}

fn mark_unended_messages(session: &mut Session, finished_at: u64) {
    for index in 0..session.messages.len() {
        if session.messages[index].role != "user" && session.messages[index].finished_at.is_none() {
            let message = &mut session.messages[index];
            message.tokens = None;
            message.context_usage = None;
            message.finished_at = Some(finished_at);
            if message.role == "tool" {
                message.text = "Tool execution interrupted".into();
                message.is_error = true;
            }
        }
    }
}
