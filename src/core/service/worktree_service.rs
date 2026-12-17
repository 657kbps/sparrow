use super::*;
use crate::core::session::WorkspaceChange;

impl Service {
    /// Prepares the session for its working directory. The returned skills are
    /// synced to the session's skill catalog so `/skill:` commands and prompt
    /// projection advertise the same skills.
    pub(super) async fn prepare_environment(
        &self,
        session: &mut Session,
    ) -> Result<(Arc<Manager>, Option<String>, Discovery)> {
        let directory = PathBuf::from(&session.cwd);
        let cwd = directory.as_path();
        let skills = skills::load(&self.shared.home, cwd).await;
        log_skill_warnings(&skills);
        let preparation = async {
            if session.worktree_identity.is_none() {
                session.worktree_identity =
                    worktree::origin_identity(&self.shared.home, cwd).await?;
            }
            worktree::available(cwd, session.worktree_identity.as_deref()).await?;
            let branch = if session.worktree_identity.is_some() {
                Some(worktree::branch(cwd, &CancellationToken::new()).await?)
            } else {
                session.git_branch.clone()
            };
            session.sync_workspace(session.cwd.clone(), branch);
            let loaded_instructions = instructions(&self.shared.home, cwd).await?;
            session.sync_instructions(loaded_instructions);
            Ok::<_, anyhow::Error>(())
        }
        .await;
        let error = preparation.err().map(|error| {
            format!(
                "Working directory unavailable ({}): {error:#}. Restore the directory or use /new.",
                session.cwd
            )
        });
        if let Some(error) = &error {
            log(
                Level::Warn,
                "Session working directory unavailable",
                json!({"sessionId":session.id,"cwd":session.cwd,"error":error}),
            );
        }
        let manager = Manager::load_with_servers(
            &self.shared.home,
            cwd,
            self.shared.changes.clone(),
            &self.shared.client_servers,
        )
        .await?;
        session.sync_mcp_catalog(manager.prompt_catalog());
        session.sync_skills(skills.prompt_catalog());
        Ok((manager, error, skills))
    }

    pub(super) fn fail_worktree(&self, active: &mut Active, result: &Result<()>, cancelled: bool) {
        let attempt = active.session.worktree_attempt.take().unwrap();
        let reason = result
            .as_ref()
            .err()
            .map(|error| {
                if model::is_provider_error(error) {
                    // Notices are saved/exported and can later be read by a
                    // model. Keep the verbatim provider reply in user-only state.
                    if !cancelled {
                        active.error = Some(model::error_for_user(error));
                    }
                    "Branch model request failed; details are available in the user interface"
                        .into()
                } else {
                    logging::error(error)
                }
            })
            .unwrap_or_default();
        let details = format!("{reason}\n{}", attempt.residuals());
        let notice = &mut active.session.notices[attempt.notice_index].1;
        notice.status = Some("worktreeError".into());
        notice.text = if cancelled {
            "Worktree creation cancelled"
        } else {
            "Worktree creation failed"
        }
        .into();
        notice.finished_at = Some(now());
        // The notice renders the reason and residuals in the transcript; also
        // raising the transient error would repeat them as a second message.
        notice.output = Some(details);
        active.session.restored_input = Some(attempt.input);
        active.session.restored_images = crate::core::images::user_image_refs(&attempt.attachments);
        log(
            Level::Warn,
            &notice.text,
            json!({"sessionId":active.session.id,"cwd":attempt.original_cwd,"baseline":attempt.baseline,"branch":attempt.branch,"path":attempt.path,"cancelled":cancelled,"error":reason}),
        );
    }

    async fn checkpoint_worktree(
        &self,
        baseline: &str,
        target: Option<(&str, &Path)>,
    ) -> Result<()> {
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Agent unavailable")?;
        let attempt = active
            .session
            .worktree_attempt
            .as_mut()
            .context("Worktree operation is no longer active")?;
        attempt.baseline = Some(baseline.into());
        if let Some((branch, path)) = target {
            attempt.branch = Some(branch.into());
            attempt.path = Some(path.to_string_lossy().into_owned());
        }
        let fields = json!({"sessionId":active.session.id,"cwd":attempt.original_cwd,"baseline":baseline,"branch":attempt.branch,"path":attempt.path});
        active
            .store
            .save(&active.session)
            .await
            .context("Cannot save worktree creation checkpoint")?;
        log(Level::Info, "Worktree creation checkpoint", fields);
        Ok(())
    }

    pub(super) async fn create_worktree(
        &self,
        input: &str,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let requirement = worktree::requirement(input).context("Invalid worktree command")?;
        let (cwd, selection, provider, timeouts, owner, expected_identity) = {
            let data = self.shared.data.lock().await;
            let active = data.as_ref().context("Agent unavailable")?;
            let selection = active
                .models
                .auxiliary_selection(&active.config)?
                .unwrap_or_else(|| active.selection.clone());
            (
                PathBuf::from(&active.session.cwd),
                selection.clone(),
                active.models.providers[&selection.provider].clone(),
                active.config.agent.timeouts(),
                active.session.owner.clone(),
                active.session.worktree_identity.clone(),
            )
        };
        // The pending notice and original input have already been saved before any git or filesystem operation.
        worktree::available(&cwd, None).await?;
        if let Some(expected) = expected_identity {
            ensure!(
                worktree::identity(&cwd, cancel).await? == expected,
                "Working directory is not the original associated worktree"
            );
        }
        let repo = worktree::preflight(&self.shared.home, &cwd, cancel).await?;
        self.checkpoint_worktree(&repo.baseline, None).await?;
        let base = worktree::generate(
            &self.shared.client,
            &provider,
            &selection,
            requirement,
            timeouts,
            cancel,
        )
        .await?;
        let mut branch = base.clone();
        let (branch, path) = loop {
            ensure!(!cancel.is_cancelled(), "Worktree creation cancelled");
            let path = repo.base.join(&branch);
            if worktree::occupied(&cwd, &branch, &path, cancel).await? {
                branch = worktree::candidate(&base)?;
                continue;
            }
            let format =
                worktree::git(&cwd, &["check-ref-format", "--branch", &branch], cancel).await?;
            ensure!(
                format.status.success(),
                "Invalid git branch name: {}",
                format.error
            );
            worktree::outside_workspaces(&cwd, &path, cancel).await?;
            self.checkpoint_worktree(&repo.baseline, Some((&branch, &path)))
                .await?;
            let git_path = worktree::git_path_argument(&path)?;
            let output = worktree::git(
                &cwd,
                &[
                    "worktree",
                    "add",
                    "--no-track",
                    "-b",
                    &branch,
                    &git_path,
                    &repo.baseline,
                ],
                cancel,
            )
            .await?;
            if output.status.success() {
                break (branch, path);
            }
            // Retry only a confirmed naming race, not permissions, hooks, disk or other git failures.
            let naming_error = worktree::naming_conflict(&output.error, &branch, &path);
            if naming_error && worktree::occupied(&cwd, &branch, &path, cancel).await? {
                branch = worktree::candidate(&base)?;
                continue;
            }
            bail!("Git worktree creation failed: {}", output.error);
        };
        ensure!(!cancel.is_cancelled(), "Worktree creation cancelled");
        let actual = worktree::git(&path, &["symbolic-ref", "--short", "HEAD"], cancel).await?;
        ensure!(
            actual.status.success() && actual.text.trim() == branch,
            "Created worktree is not on the target branch"
        );
        let common = worktree::git(
            &path,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            cancel,
        )
        .await?;
        ensure!(
            common.status.success()
                && tokio::fs::canonicalize(common.text.trim()).await? == repo.common,
            "Created worktree belongs to a different repository"
        );
        let identity = worktree::mark_identity(&path, cancel).await?;
        ensure!(!cancel.is_cancelled(), "Worktree creation cancelled");
        worktree::register(&self.shared.home, &path, &owner, &identity)
            .await
            .context("Cannot save worktree origin")?;
        ensure!(!cancel.is_cancelled(), "Worktree creation cancelled");
        let skills = skills::load(&self.shared.home, &path).await;
        log_skill_warnings(&skills);
        let instructions = instructions(&self.shared.home, &path).await?;
        let prompts = prompts::load(&self.shared.home, &path).await?;
        ensure!(!cancel.is_cancelled(), "Worktree creation cancelled");
        let manager = Manager::load_with_servers(
            &self.shared.home,
            &path,
            self.shared.changes.clone(),
            &self.shared.client_servers,
        )
        .await?;
        let old_manager = {
            let mut data = self.shared.data.lock().await;
            let active = data.as_mut().context("Agent unavailable")?;
            ensure!(!cancel.is_cancelled(), "Worktree creation cancelled");
            let mut next = active.session.clone();
            let attempt = next
                .worktree_attempt
                .take()
                .context("Worktree operation is no longer active")?;
            // Clear the preparation notices at this message boundary, not
            // notices belonging to earlier, established conversation turns.
            // With no user conversation yet, only the successful command remains.
            let (at, mut notice) = next.notices.remove(attempt.notice_index);
            let has_conversation = next.messages.iter().any(|message| message.role == "user");
            next.notices.retain(|(position, notice)| {
                has_conversation && (*position < at
                    // Compaction notices carry context-usage boundaries and
                    // belong to the existing conversation, not preparation.
                    || matches!(notice.status.as_deref(), Some("compacting" | "compacted" | "compactionError" | "worked")))
            });
            next.sync_workspace(path.to_string_lossy().into_owned(), Some(branch.clone()));
            next.worktree_identity = Some(identity);
            next.sync_instructions(instructions);
            next.sync_mcp_catalog(manager.prompt_catalog());
            next.sync_skills(skills.prompt_catalog());
            next.sync_tools(available_tools(&active.config, &manager)?);
            next.restored_input = None;
            next.restored_images.clear();
            next.workspace_changes.push(WorkspaceChange {
                at: next.messages.len(),
                from: cwd.to_string_lossy().into_owned(),
                to: next.cwd.clone(),
                baseline: repo.baseline.clone(),
            });
            notice.status = Some("worktreeCreated".into());
            notice.text = format!("Worktree created ({branch})");
            notice.finished_at = Some(now());
            next.notices.push((at, notice));
            let mut message = Message::user(requirement.into());
            message.display_text = Some(attempt.display_text.unwrap_or_else(|| input.to_owned()));
            message.images = attempt.attachments;
            crate::core::images::ensure_assets(&self.shared.home, &message.images);
            let first_message = !next.messages.iter().any(|m| m.role == "user");
            next.messages.push(message);
            // This single snapshot commits directory, notice, model input and display text together.
            active.store.save_cancellable(&next, cancel).await.context(
                "Cannot save completed worktree state; working directory was not switched",
            )?;
            active.permissions.sandbox.set_workspace(&path)?;
            active.session = next;
            let index = active.session.messages.len() - 1;
            self.emit_message(index, &active.session.messages[index]);
            active.prompts = prompts;
            active.skills = skills;
            active.directory_error = None;
            active.error = None;
            if first_message {
                // The requirement is the session's first user message and can be titled now.
                self.schedule_title(active).await;
            }
            std::mem::replace(&mut active.mcp, manager)
        };
        self.changed();
        mcp::changed(&self.shared.catalog_changes);
        log(
            Level::Info,
            "Worktree created",
            json!({"sessionId":self.state().await?.session_id,"originalCwd":cwd,"cwd":path,"baseline":repo.baseline,"branch":branch}),
        );
        old_manager.close().await;
        Ok(())
    }
}
