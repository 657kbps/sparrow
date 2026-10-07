use std::time::Duration;

use anyhow::Result;
use crossterm::{
    SynchronizedUpdate,
    event::{
        DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
        EnableFocusChange, EnableMouseCapture, EventStream, KeyboardEnhancementFlags,
        PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
    },
    execute,
    terminal::EndSynchronizedUpdate,
};
use futures_util::StreamExt;
use tokio::sync::mpsc;

use super::{App, Command, Update};
use super::{
    render,
    terminal_integration::{Integration, Notification},
};
use crate::logging::{Level, log};
use serde_json::json;

struct TerminalGuard {
    keyboard_enhanced: bool,
    integration: Integration,
}
impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if self.keyboard_enhanced {
            let _ = execute!(std::io::stdout(), PopKeyboardEnhancementFlags);
        }
        let _ = execute!(
            std::io::stdout(),
            EndSynchronizedUpdate,
            DisableBracketedPaste,
            DisableFocusChange,
            DisableMouseCapture
        );
        ratatui::restore();
        if let Err(error) = self
            .integration
            .restore_title(&mut std::io::stdout().lock())
        {
            log(
                Level::Warn,
                "Cannot restore terminal title",
                json!({"error": error.to_string()}),
            );
        }
        log(Level::Info, "Terminal restored", json!({}));
    }
}

/// Hide before writing any diff, then position before showing: this also works without synchronized updates.
pub(super) fn draw_frame<B: ratatui::backend::Backend>(
    terminal: &mut ratatui::Terminal<B>,
    app: &mut App,
) -> std::result::Result<(), B::Error> {
    terminal.hide_cursor()?;
    let mut cursor = None;
    terminal.draw(|frame| {
        cursor = render::render_frame(frame, app);
    })?;
    if let Some(position) = cursor {
        terminal.set_cursor_position(position)?;
        terminal.show_cursor()?;
    }
    Ok(())
}

/// Own terminal setup, input events and restoration, independently of core startup.
pub(crate) async fn run(
    app: &mut App,
    commands: &mpsc::Sender<Command>,
    updates: &mut mpsc::Receiver<Update>,
) -> Result<()> {
    // Restore even if terminal initialization fails partway through.
    let mut guard = TerminalGuard {
        keyboard_enhanced: false,
        integration: Integration::new(),
    };
    let result = run_terminal(app, commands, updates, &mut guard).await;
    if let Err(error) = &result {
        notify(
            &guard.integration,
            &Notification::error(&format!("{error:#}")),
        );
    }
    result
}

fn notify(integration: &Integration, notification: &Notification) {
    if let Err(error) = integration.notify(&mut std::io::stdout().lock(), notification) {
        // Notification failures must not stop the task or recursively notify errors.
        log(
            Level::Warn,
            "Cannot send terminal notification",
            json!({"error": error.to_string()}),
        );
    }
}

fn sync_title(integration: &mut Integration, session_title: &str) {
    if let Err(error) = integration.set_title(&mut std::io::stdout().lock(), session_title) {
        log(
            Level::Warn,
            "Cannot set terminal title",
            json!({"error": error.to_string()}),
        );
    }
}

async fn run_terminal(
    app: &mut App,
    commands: &mpsc::Sender<Command>,
    updates: &mut mpsc::Receiver<Update>,
    guard: &mut TerminalGuard,
) -> Result<()> {
    let mut terminal = ratatui::try_init()?;
    sync_title(&mut guard.integration, &app.state.session_title);
    execute!(std::io::stdout(), EnableBracketedPaste, EnableMouseCapture)?;
    match super::theme::initialize() {
        Ok(pending) => {
            if !pending.is_empty() {
                app.editor.insert_str(pending);
            }
        }
        Err(error) => log(
            Level::Warn,
            "Terminal palette unavailable; using fallback colors",
            json!({"error":error.to_string()}),
        ),
    }
    // Enable focus reports after palette probing, so its parser cannot consume them.
    // Report modified characters such as Ctrl+backtick distinctly.
    execute!(
        std::io::stdout(),
        EnableFocusChange,
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
    )?;
    guard.keyboard_enhanced = true;
    log(Level::Info, "Terminal initialized", json!({}));
    let mut events = EventStream::new();
    let mut tick = tokio::time::interval(Duration::from_millis(50));
    let mut paste_task = None;
    let mut paste_session = None;
    let mut git_tick = tokio::time::interval(Duration::from_secs(2));
    git_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut git_cwd = app.state.cwd.clone();
    let mut git_task = Some(Box::pin(super::git::branch(git_cwd.clone())));
    loop {
        app.drain_queue(commands);
        app.tick(std::time::Instant::now(), commands);
        if git_cwd != app.state.cwd {
            git_cwd = app.state.cwd.clone();
            app.git_branch = None;
            // Dropping the old future kills its child process, if still running.
            git_task = Some(Box::pin(super::git::branch(git_cwd.clone())));
        }
        sync_title(&mut guard.integration, &app.state.session_title);
        for notification in std::mem::take(&mut app.notifications) {
            notify(&guard.integration, &notification);
        }
        if app.clipboard_paste_pending && paste_task.is_none() {
            paste_session = Some(app.state.session_id.clone());
            paste_task = Some(Box::pin(super::paste::read()));
        }
        if let Some(text) = app.clipboard.take() {
            app.finish_clipboard_copy(super::clipboard::copy(&text));
        }
        std::io::stdout().sync_update(|_| draw_frame(&mut terminal, app))??;
        tokio::select! {
            // Apply a ready focus change before a simultaneous core update.
            biased;
            event = events.next() => match event {
                Some(Ok(event)) => {
                    guard.integration.handle_focus(&event);
                    if app.handle(event, commands) { break; }
                },
                Some(Err(error)) => return Err(error.into()),
                None => break,
            },
            update = updates.recv() => match update {
                Some(update) => app.update(update),
                None => anyhow::bail!("Core worker disconnected"),
            },
            result = async {
                match paste_task.as_mut() {
                    Some(task) => task.await,
                    None => std::future::pending().await,
                }
            } => {
                paste_task = None;
                if paste_session.take().as_ref() == Some(&app.state.session_id) {
                    app.finish_clipboard_paste(result);
                } else {
                    app.clipboard_paste_pending = false;
                }
            },
            branch = async {
                match git_task.as_mut() {
                    Some(task) => task.await,
                    None => std::future::pending().await,
                }
            } => {
                git_task = None;
                if git_cwd == app.state.cwd {
                    app.git_branch = branch;
                }
            },
            _ = git_tick.tick() => {
                if git_task.is_none() {
                    git_task = Some(Box::pin(super::git::branch(git_cwd.clone())));
                }
            },
            _ = tick.tick() => {},
        }
    }
    Ok(())
}
