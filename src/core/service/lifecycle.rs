//! Session initialization, replacement, deletion, config reload, and model cycling.
use super::*;

impl Service {
    pub(super) async fn initialize(&self, resume: bool, id: Option<&str>) -> Result<()> {
        ensure!(
            self.shared.data.lock().await.is_none(),
            "Agent is already initialized"
        );
        let (config, models) = config::load(&self.shared.home).await?;
        let default_selection = models.default_selection(&config)?;
        let owner = worktree::owner(&self.shared.home, &self.shared.cwd).await?;
        let store = Store::new(&self.shared.home, &owner).with_shutdown(self.shared.exit.clone());
        let mut session = if resume { store.load(id).await? } else { None }
            .unwrap_or_else(|| Session::new(&self.shared.cwd, &default_selection, String::new()));
        session.owner = owner.to_string_lossy().into_owned();
        let selection = restored_selection(&config, &models, &session)?;
        session.select(&selection);
        let (mcp, directory_error, skills) = self.prepare_environment(&mut session).await?;
        mcp.restore_declarations(&session.current_tools())?;
        session.sync_tools(available_tools(&config, &mcp)?);
        let permissions =
            SessionPermissions::new(Path::new(&session.cwd), &config.sandbox.writable_roots)?;
        for update in permissions.runtime_context_updates(&session) {
            session.sync_runtime_context(update);
        }
        if resume {
            store.save(&session).await?;
        }
        let prompts = prompts::load(&self.shared.home, Path::new(&session.cwd)).await?;
        let mut data = self.shared.data.lock().await;
        *data = Some(Active {
            config,
            models,
            prompts,
            skills,
            selection,
            session,
            store,
            mcp,
            busy: false,
            error: None,
            retry_notices: Vec::new(),
            compactions: Vec::new(),
            permissions,
            job: JobSlot::default(),
            directory_error,
        });
        if resume && let Some(active) = data.as_ref() {
            self.schedule_title(active).await;
        }
        self.changed();
        log(Level::Info, "Agent initialized", json!({"resume": resume}));
        Ok(())
    }

    pub(super) async fn replace(&self, id: Option<&str>) -> Result<()> {
        ensure!(
            !self
                .shared
                .data
                .lock()
                .await
                .as_ref()
                .context("Initialize the agent first")?
                .busy,
            "Wait for the active operation to finish"
        );
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Initialize the agent first")?;
        ensure!(!active.busy, "Wait for the active operation to finish");
        active.session.select(&active.selection);
        active.store.save(&active.session).await?;
        let mut next = match id {
            Some(id) => active
                .store
                .load(Some(id))
                .await?
                .context("Session does not exist")?,
            None => {
                // A new session continues in the current session's working
                // directory instead of the program startup directory. When the
                // current directory cannot host a session, fall back to the
                // startup directory so /new still escapes a missing workspace.
                let mut cwd = PathBuf::from(&active.session.cwd);
                if !usable_directory(&self.shared.home, &cwd).await {
                    cwd.clone_from(&self.shared.cwd);
                    worktree::available(&cwd, None).await?;
                }
                let mut session = Session::new(&cwd, &active.selection, String::new());
                session.owner.clone_from(&active.session.owner);
                session
            }
        };
        let selection = if id.is_some() {
            restored_selection(&active.config, &active.models, &next)?
        } else {
            active.selection.clone()
        };
        next.select(&selection);
        let (manager, directory_error, skills) = self.prepare_environment(&mut next).await?;
        let prompts = prompts::load(&self.shared.home, Path::new(&next.cwd)).await?;
        manager.restore_declarations(&next.current_tools())?;
        next.sync_tools(available_tools(&active.config, &manager)?);
        let permissions =
            SessionPermissions::new(Path::new(&next.cwd), &active.config.sandbox.writable_roots)?;
        for update in permissions.runtime_context_updates(&next) {
            next.sync_runtime_context(update);
        }
        if id.is_some() {
            active.store.save(&next).await?;
        }
        active.mcp.close().await;
        active.mcp = manager;
        active.session = next;
        active.retry_notices.clear();
        active.compactions.clear();
        active.prompts = prompts;
        active.skills = skills;
        active.selection = selection;
        active.permissions = permissions;
        active.error = None;
        active.directory_error = directory_error;
        if id.is_some() {
            self.schedule_title(active).await;
        }
        // The previous session's released shell groups belong to that session.
        self.shared.processes.terminate_background();
        self.settings_changed();
        Ok(())
    }

    // Deleting the active session also replaces it with a fresh one. replace()
    // saves the old snapshot first, so the delete runs after it and the next
    // save cannot resurrect the removed file.
    pub(super) async fn delete_session(&self, id: &str) -> Result<()> {
        let active_id = {
            let data = self.shared.data.lock().await;
            let active = data.as_ref().context("Initialize the agent first")?;
            ensure!(!active.busy, "Wait for the active operation to finish");
            active.session.id.clone()
        };
        if active_id == id {
            self.replace(None).await?;
        }
        let store = self
            .shared
            .data
            .lock()
            .await
            .as_ref()
            .context("Initialize the agent first")?
            .store
            .clone();
        store.delete(id).await
    }

    pub(super) async fn reload(&self) -> Result<()> {
        {
            let data = self.shared.data.lock().await;
            ensure!(
                !data.as_ref().context("Initialize the agent first")?.busy,
                "Wait for the active operation to finish"
            );
        }
        // Prepare everything before touching the current manager, settings or history.
        let (config, models) = config::reload(&self.shared.home).await?;
        let writable_roots =
            crate::core::sandbox::Sandbox::resolve_writable_roots(&config.sandbox.writable_roots)?;
        let cwd = PathBuf::from(
            self.shared
                .data
                .lock()
                .await
                .as_ref()
                .context("Initialize the agent first")?
                .session
                .cwd
                .clone(),
        );
        worktree::available(&cwd, None).await?;
        let skills = skills::load(&self.shared.home, &cwd).await;
        log_skill_warnings(&skills);
        let instructions = instructions(&self.shared.home, &cwd, &skills).await?;
        let prompts = prompts::load(&self.shared.home, &cwd).await?;
        let manager = Manager::load_with_servers(
            &self.shared.home,
            &cwd,
            self.shared.changes.clone(),
            &self.shared.client_servers,
        )
        .await?;
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Initialize the agent first")?;
        ensure!(!active.busy, "Wait for the active operation to finish");
        ensure!(
            !self.shared.closing.load(Ordering::Relaxed),
            "Core is shutting down"
        );
        let selection = models.fallback_selection(&config, Some(&active.selection))?;
        let model_fallback = selection.provider != active.selection.provider
            || selection.model.id != active.selection.model.id;
        let thinking_fallback = selection.thinking != active.selection.thinking;
        let previous = (
            active.session.provider.clone(),
            active.session.model.clone(),
            active.session.thinking_level.clone(),
        );
        let declarations = available_tools(&config, &manager)?;
        let previous_context = (
            active.session.instructions.clone(),
            active.session.initial_instructions.clone(),
            active.session.initial_mcp_catalog.clone(),
            active.session.initial_tools.clone(),
            active.session.context_changes.clone(),
        );
        active.session.sync_instructions(instructions);
        active.session.sync_mcp_catalog(manager.prompt_catalog());
        active.session.sync_tools(declarations);
        active.session.select(&selection);
        if let Err(error) = active.store.save(&active.session).await {
            (
                active.session.provider,
                active.session.model,
                active.session.thinking_level,
            ) = previous;
            (
                active.session.instructions,
                active.session.initial_instructions,
                active.session.initial_mcp_catalog,
                active.session.initial_tools,
                active.session.context_changes,
            ) = previous_context;
            return Err(error).context("Cannot save reloaded session configuration");
        }
        active.mcp.close().await;
        active
            .permissions
            .sandbox
            .replace_writable_roots(writable_roots);
        active.config = config;
        active.models = models;
        active.prompts = prompts;
        active.skills = skills;
        active.selection = selection;
        active.mcp = manager;
        // A newly enabled auxiliary model can title a session whose first user message is already saved.
        self.schedule_title(active).await;
        self.settings_changed();
        log(
            Level::Info,
            "Configuration reloaded",
            json!({"modelFallback": model_fallback, "thinkingFallback": thinking_fallback}),
        );
        Ok(())
    }

    pub(super) async fn cycle_model(&self) -> Result<()> {
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Initialize the agent first")?;
        ensure!(
            active.session.worktree_attempt.is_none(),
            "Wait for worktree creation to finish"
        );
        let choices = settings::model_choices(active)?;
        ensure!(
            !choices.is_empty(),
            "No available models; configure provider credentials"
        );
        let index = choices
            .iter()
            .position(|selection| {
                selection.provider == active.selection.provider
                    && selection.model.id == active.selection.model.id
            })
            .map(|index| (index + 1) % choices.len())
            .unwrap_or(0);
        active.selection = choices[index].clone();
        self.settings_changed();
        Ok(())
    }

    pub(super) async fn cycle_thinking(&self) -> Result<()> {
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Initialize the agent first")?;
        ensure!(
            active.session.worktree_attempt.is_none(),
            "Wait for worktree creation to finish"
        );
        let levels = active.selection.model.levels();
        let index = levels
            .iter()
            .position(|v| *v == active.selection.thinking)
            .unwrap_or(0);
        active.selection.thinking = levels[(index + 1) % levels.len()].clone();
        self.settings_changed();
        Ok(())
    }
}

pub(super) fn sync_model_context(
    session: &mut Session,
    config: &Config,
    manager: &Manager,
) -> Result<bool> {
    let tools_changed = session.sync_tools(available_tools(config, manager)?);
    let catalog_changed = session.sync_mcp_catalog(manager.prompt_catalog());
    Ok(tools_changed || catalog_changed)
}

pub(super) fn available_tools(
    config: &Config,
    manager: &Manager,
) -> Result<Vec<registry::Declaration>> {
    let mut declarations = tools::definitions();
    if config.search.is_some() {
        declarations.extend(super::super::web::definitions());
    }
    declarations.extend(manager.declarations());
    Ok(declarations)
}

fn restored_selection(config: &Config, models: &Models, session: &Session) -> Result<Selection> {
    if models.find(&session.provider, &session.model).is_some() {
        models.select(
            config,
            &session.provider,
            &session.model,
            Some(&session.thinking_level),
        )
    } else {
        models.default_selection(config)
    }
}

// Mirrors the directory checks of prepare_environment: a new session may only
// inherit the current directory when its preparation would not report a
// directory error. The skill catalog cannot make a read fail, so the probe
// stays on the instruction files and leaves skill discovery to the caller.
async fn usable_directory(home: &Path, cwd: &Path) -> bool {
    let Ok(identity) = worktree::origin_identity(home, cwd).await else {
        return false;
    };
    worktree::available(cwd, identity.as_deref()).await.is_ok()
        && instruction_sections(home, cwd).await.is_ok()
}

/// The `AGENTS.md` sections of the instruction block.
async fn instruction_sections(home: &Path, cwd: &Path) -> Result<Vec<String>> {
    let mut sections = vec![];
    for file in [
        home.join(".config/sparrow/AGENTS.md"),
        cwd.join("AGENTS.md"),
    ] {
        match tokio::fs::read_to_string(&file).await {
            Ok(text) if !text.trim().is_empty() => {
                sections.push(format!("Instructions from {}:\n{text}", file.display()))
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(e)
                    .with_context(|| format!("Cannot read instructions: {}", file.display()));
            }
        }
    }
    Ok(sections)
}

/// Instructions for one working directory. The catalog comes from the discovery
/// that also produced the `/skill:` commands, so the prompt and the commands
/// can never advertise different skills.
pub(super) async fn instructions(home: &Path, cwd: &Path, skills: &Discovery) -> Result<String> {
    let mut sections = instruction_sections(home, cwd).await?;
    // Skills ride along with the instructions so every historical prompt
    // projection carries the catalog that was live at its boundary.
    let catalog = skills.catalog();
    if !catalog.is_empty() {
        sections.push(catalog);
    }
    Ok(sections.join("\n\n"))
}

/// Discovery problems never block loading, but the user should see them.
pub(super) fn log_skill_warnings(discovery: &Discovery) {
    for warning in &discovery.warnings {
        log(Level::Warn, "Skill discovery", json!({"warning": warning}));
    }
}
