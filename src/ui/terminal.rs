use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use anyhow::Result;
#[cfg(not(windows))]
use crossterm::event::{
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::{
    SynchronizedUpdate,
    event::{
        DisableFocusChange, DisableMouseCapture, EnableBracketedPaste, EnableFocusChange,
        EnableMouseCapture, EventStream,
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

#[path = "terminal_job_control.rs"]
mod job_control;
use job_control::JobControl;

#[path = "terminal_output.rs"]
mod output;
use output::Terminal as UiTerminal;

use super::terminal_responses as responses;
use responses::{ColorResponses, Input};

#[cfg(all(test, unix))]
#[path = "terminal_palette_test.rs"]
mod palette_tests;

#[cfg(all(test, unix))]
#[path = "terminal_title_test.rs"]
mod title_tests;

#[cfg(all(test, unix))]
#[path = "terminal_job_control_test.rs"]
mod job_control_tests;

struct TerminalGuard {
    active: bool,
    #[cfg(not(windows))]
    keyboard_enhanced: bool,
    integration: Integration,
}
impl TerminalGuard {
    fn restore(&mut self) {
        if !std::mem::take(&mut self.active) {
            return;
        }
        #[cfg(not(windows))]
        if std::mem::take(&mut self.keyboard_enhanced) {
            let _ = execute!(std::io::stdout(), PopKeyboardEnhancementFlags);
        }
        let _ = super::disable_bracketed_paste(&mut std::io::stdout());
        let _ = execute!(
            std::io::stdout(),
            EndSynchronizedUpdate,
            DisableFocusChange,
            DisableMouseCapture,
            crossterm::cursor::Show
        );
        // A hung-up terminal can reject stderr as well as stdout. Avoid
        // restore()'s eprintln!: even reporting a cleanup failure could panic
        // before the worker has cleaned up its children.
        if let Err(error) = ratatui::try_restore() {
            log(
                Level::Warn,
                "Cannot restore terminal modes",
                json!({"error": error.to_string()}),
            );
        }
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

    fn enable_keyboard(&mut self) -> Result<()> {
        execute!(std::io::stdout(), EnableFocusChange)?;
        // Crossterm's Windows backend uses native console key events and rejects
        // Kitty enhancement commands, even inside Windows Terminal/ConPTY.
        #[cfg(not(windows))]
        {
            // Distinguish autorepeat from a second Ctrl+D press on capable terminals.
            // Restore even if writing the enhancement command fails partway through.
            self.keyboard_enhanced = true;
            execute!(
                std::io::stdout(),
                PushKeyboardEnhancementFlags(
                    KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                        | KeyboardEnhancementFlags::REPORT_EVENT_TYPES
                )
            )?;
        }
        Ok(())
    }

    async fn suspend(
        &mut self,
        job_control: &JobControl,
        terminal: &mut UiTerminal<std::io::Stdout>,
        events: &mut Option<EventStream>,
    ) -> Result<()> {
        // Stop the input poller before returning the terminal to the shell.
        drop(events.take());
        self.restore();
        job_control.suspend().await?;
        // SIGCONT may come from `bg`, not `fg`. suspend waits for foreground
        // ownership before enabling modes or restarting the input poller.
        self.active = true;
        crossterm::terminal::enable_raw_mode()?;
        execute!(
            std::io::stdout(),
            crossterm::terminal::EnterAlternateScreen,
            crossterm::terminal::Clear(crossterm::terminal::ClearType::All),
            EnableBracketedPaste,
            EnableMouseCapture
        )?;
        self.enable_keyboard()?;
        self.integration
            .handle_focus(&crossterm::event::Event::FocusGained);
        // Discard diff buffers and pick up any size change while stopped. Do
        // not reinstall the global panic hook on each resume.
        *terminal = UiTerminal::new(std::io::stdout())?;
        *events = Some(EventStream::new());
        log(Level::Info, "Terminal resumed", json!({}));
        Ok(())
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        self.restore();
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
    match cursor {
        Some(position) => {
            terminal.set_cursor_position(position)?;
            terminal.show_cursor()?;
        }
        // A hidden cursor stays where it last was, and terminals place input-method
        // composition and its candidate window at the cursor. Park it in the corner
        // while no widget owns text input, so the input line and the activity menu
        // are not left looking focused.
        None => terminal.set_cursor_position(PARKED_CURSOR)?,
    }
    Ok(())
}

/// Where the hardware cursor waits while no widget offers text input.
const PARKED_CURSOR: ratatui::layout::Position = ratatui::layout::Position::ORIGIN;

/// Own terminal setup, input events and restoration, independently of core startup.
pub(crate) async fn run(
    app: &mut App,
    commands: &mpsc::Sender<Command>,
    updates: &mut mpsc::Receiver<Update>,
) -> Result<()> {
    // Restore even if terminal initialization fails partway through.
    let mut guard = TerminalGuard {
        active: false,
        #[cfg(not(windows))]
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

fn route_input(
    input: Vec<Input>,
    colors: &mut super::theme::ColorProbe,
    pending: &mut VecDeque<crossterm::event::Event>,
    app: &mut App,
) {
    for item in input {
        match item {
            Input::Event(event) => pending.push_back(event),
            Input::Color(body) => {
                if colors.apply(&body) {
                    app.cache.invalidate();
                }
            }
        }
    }
}

fn refresh_colors(colors: &mut super::theme::ColorProbe, app: &mut App) {
    match colors.refresh() {
        Ok(true) => app.cache.invalidate(),
        Ok(false) => {}
        Err(error) => log(
            Level::Warn,
            "Cannot refresh terminal palette",
            json!({"error": error.to_string()}),
        ),
    }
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
    // Register before entering raw mode so an external SIGTSTP cannot bypass cleanup.
    let mut job_control = JobControl::new()?;
    guard.active = true;
    // Ratatui's init helpers install a hook that prints restoration failures to
    // stderr. Both streams may be hung up, so keep restoration fallible here.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = ratatui::try_restore();
        hook(info);
    }));
    crossterm::terminal::enable_raw_mode()?;
    execute!(std::io::stdout(), crossterm::terminal::EnterAlternateScreen)?;
    let mut terminal = UiTerminal::new(std::io::stdout())?;
    sync_title(&mut guard.integration, &app.state.session_title);
    execute!(std::io::stdout(), EnableBracketedPaste, EnableMouseCapture)?;
    // One input owner at a time. On Unix the response adapter stays alive
    // across SSH delays and suspend/resume. Windows probes VT defaults during
    // initialize(), before EventStream exists, and replays non-response input
    // before handing ownership to the VT-aware Windows console event reader.
    // EnableBracketedPaste owns VT input mode while that reader is active.
    let mut colors = super::theme::ColorProbe::default();
    let mut responses = ColorResponses::new(
        std::env::var_os("SSH_CONNECTION").is_some() || std::env::var_os("SSH_TTY").is_some(),
    );
    let mut pending_events = VecDeque::new();
    if let Err(error) = super::theme::load_user_theme() {
        log(
            Level::Warn,
            "Cannot load theme.json; using default theme",
            json!({"error": error.to_string()}),
        );
    }
    if let Err(error) = super::theme::initialize() {
        log(
            Level::Warn,
            "Terminal palette unavailable; using fallback colors",
            json!({"error":error.to_string()}),
        );
    }
    // Focus reports are independent of the color response adapter.
    // Report modified characters such as Ctrl+backtick distinctly.
    guard.enable_keyboard()?;
    log(Level::Info, "Terminal initialized", json!({}));
    let mut events = Some(EventStream::new());
    let mut tick = tokio::time::interval(Duration::from_millis(50));
    let mut paste_task = None;
    let mut paste_session = None;
    let mut git_tick = tokio::time::interval(Duration::from_secs(2));
    git_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut git_cwd = app.state.cwd.clone();
    let mut git_task = Some(Box::pin(super::git::branch(git_cwd.clone())));
    'terminal: loop {
        while let Some(event) = pending_events.pop_front() {
            // Raw mode disables ISIG, so Ctrl+Z is an input event. OSC
            // terminators have already been consumed before any shortcuts.
            if job_control::is_suspend_key(&event) {
                if matches!(&event, crossterm::event::Event::Key(key)
                    if key.kind == crossterm::event::KeyEventKind::Press)
                {
                    responses.reset();
                    guard
                        .suspend(&job_control, &mut terminal, &mut events)
                        .await?;
                    refresh_colors(&mut colors, app);
                }
                continue;
            }
            if matches!(event, crossterm::event::Event::FocusGained) {
                refresh_colors(&mut colors, app);
            }
            guard.integration.handle_focus(&event);
            if app.handle(event, commands) {
                break 'terminal;
            }
        }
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
        std::io::stdout().sync_update(|_| draw_frame(&mut terminal.inner, app))??;
        tokio::select! {
            // Apply a ready focus change before a simultaneous core update.
            biased;
            _ = job_control.requested() => {
                // The shell takes input ownership while stopped. Do not retain
                // an unfinished frame whose tail it may consume in cooked mode.
                responses.reset();
                guard.suspend(&job_control, &mut terminal, &mut events).await?;
                refresh_colors(&mut colors, app);
            },
            event = events.as_mut().expect("Active terminal event stream").next() => match event {
                Some(Ok(event)) => {
                    route_input(
                        responses.push(event, Instant::now()),
                        &mut colors,
                        &mut pending_events,
                        app,
                    );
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
            _ = tick.tick() => {
                route_input(responses.expire(Instant::now()), &mut colors, &mut pending_events, app);
            },
        }
    }
    Ok(())
}
