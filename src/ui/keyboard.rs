use super::{App, Command, SCROLL_LINES, Screen, slash::Action as SlashAction};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui_textarea::CursorMove;
use tokio::sync::mpsc;

pub fn handle(app: &mut App, key: KeyEvent, commands: &mpsc::Sender<Command>) -> bool {
    if app.worktree_creation().is_some() {
        if key.code == KeyCode::Esc {
            app.escape(std::time::Instant::now());
        }
        return key.code == KeyCode::Char('d')
            && key.modifiers.contains(KeyModifiers::CONTROL)
            && request_exit(app, key);
    }
    // Full Access is a session-wide switch and stays available while generating,
    // while a permission popup owns the input, and while the queue is open.
    if matches!(app.screen, Screen::Conversation)
        && key.modifiers == KeyModifiers::CONTROL
        && key.code == KeyCode::Char('y')
    {
        if key.kind == KeyEventKind::Press {
            app.send(commands, Command::ToggleFullAccess);
        }
        return false;
    }
    // Queue navigation takes precedence over history and submission.
    if matches!(app.screen, Screen::Conversation) {
        if key.code == KeyCode::Char('o') && key.modifiers == KeyModifiers::CONTROL {
            app.toggle_queue();
            return false;
        }
        if super::tasks::handle(app, key, commands) {
            return false;
        }
        if app.queue.expanded {
            if key.code == KeyCode::Char('d') && key.modifiers.contains(KeyModifiers::CONTROL) {
                return request_exit(app, key);
            }
            match key.code {
                KeyCode::Esc => app.close_queue(),
                KeyCode::Up => app.queue.select(-1),
                KeyCode::Down => app.queue.select(1),
                KeyCode::Enter if key.modifiers == KeyModifiers::ALT => {
                    app.steer_selected(commands);
                }
                KeyCode::Enter if key.modifiers.is_empty() => {
                    if app.queue.editing.is_some() {
                        app.save_queued();
                    } else {
                        app.edit_queued();
                    }
                }
                KeyCode::Enter if !key.modifiers.contains(KeyModifiers::SHIFT) => {}
                KeyCode::Char('v')
                    if app.queue.editing.is_some()
                        && key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    app.request_clipboard_paste();
                }
                _ if app.queue.editing.is_some() => conversation(app, key, commands),
                _ => {}
            }
            return false;
        }
    }
    // Legacy queue controls remain available during generation.
    if matches!(app.screen, Screen::Conversation)
        && key.modifiers == KeyModifiers::CONTROL
        && matches!(key.code, KeyCode::Up | KeyCode::Down)
    {
        match key.code {
            KeyCode::Down => app.restore_last_queued(),
            KeyCode::Up => app.send_first_queued(commands, true),
            _ => unreachable!(),
        }
        return false;
    }
    if app.state.permission_request.is_some() {
        if key.kind == KeyEventKind::Repeat && app.permission.reason.is_none() {
            return false;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('c') => {
                    app.send(commands, Command::Cancel);
                    return false;
                }
                KeyCode::Char('d') => return request_exit(app, key),
                KeyCode::Char('v') if app.permission.reason.is_some() => {
                    app.request_clipboard_paste();
                    return false;
                }
                _ => {}
            }
        }
        super::permission::handle(app, key, commands);
        return false;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL)
        && let Some(exit) = shortcut(app, key, commands)
    {
        return exit;
    }
    if key.code == KeyCode::BackTab
        || (key.code == KeyCode::Tab && key.modifiers.contains(KeyModifiers::SHIFT))
    {
        app.send(commands, Command::CycleThinking);
        return false;
    }
    if !overlay(app, key.code, commands) {
        conversation(app, key, commands);
    }
    false
}

pub(super) fn request_exit(app: &mut App, key: KeyEvent) -> bool {
    key.kind == KeyEventKind::Press && app.request_exit(std::time::Instant::now())
}

fn shortcut(app: &mut App, key: KeyEvent, commands: &mpsc::Sender<Command>) -> Option<bool> {
    match key.code {
        KeyCode::Char('d') => return Some(request_exit(app, key)),
        KeyCode::Char('v') => app.request_clipboard_paste(),
        // These removed shortcuts must not fall through to TextArea's own bindings.
        KeyCode::Char('h' | 'n') => {}
        KeyCode::Char('`') if key.modifiers == KeyModifiers::CONTROL => super::mcp::toggle(app),
        KeyCode::Char('p') => {
            app.send(commands, Command::CycleModel);
        }
        KeyCode::Char('r') => {
            list_sessions(app, commands);
        }
        KeyCode::Char('c') => app.request_input_copy(),
        _ => return None,
    }
    Some(false)
}

fn list_sessions(app: &mut App, commands: &mpsc::Sender<Command>) -> bool {
    if !app.send(commands, Command::ListSessions) {
        return false;
    }
    app.confirm = None;
    app.screen = Screen::Sessions {
        entries: vec![],
        selected: 0,
        loading: true,
        scroll: 0,
        rows: 0,
    };
    true
}

fn overlay(app: &mut App, code: KeyCode, commands: &mpsc::Sender<Command>) -> bool {
    // The delete confirmation is modal over the sessions list.
    if app.confirm.is_some() && matches!(app.screen, Screen::Sessions { .. }) {
        super::confirm::handle(app, code, commands);
        return true;
    }
    match &mut app.screen {
        Screen::Sessions {
            entries,
            selected,
            scroll,
            rows,
            ..
        } => match code {
            KeyCode::Esc => app.screen = Screen::Conversation,
            KeyCode::Up => *selected = selected.saturating_sub(1),
            KeyCode::Down => {
                *selected = selected
                    .saturating_add(1)
                    .min(entries.len().saturating_sub(1))
            }
            KeyCode::PageUp | KeyCode::PageDown => {
                (*selected, *scroll) = super::paging::page(
                    *selected,
                    *scroll,
                    *rows,
                    entries.len(),
                    code == KeyCode::PageDown,
                );
            }
            KeyCode::Home => *selected = 0,
            KeyCode::End => *selected = entries.len().saturating_sub(1),
            KeyCode::Delete => {
                let opened = entries.get(*selected).map(|entry| {
                    super::confirm::Confirm::new(entry.id.clone(), entry.title.clone())
                });
                if let Some(opened) = opened {
                    app.confirm = Some(opened);
                }
            }
            KeyCode::Enter => {
                if let Some(entry) = entries.get(*selected) {
                    let id = entry.id.clone();
                    app.request_session(commands, Command::ResumeSession(id));
                }
            }
            _ => {}
        },
        Screen::Mcp { .. } => super::mcp::handle(app, code, commands),
        Screen::Conversation => return false,
    }
    true
}

fn conversation(app: &mut App, key: KeyEvent, commands: &mpsc::Sender<Command>) {
    // The rewind picker is modal while open: it owns every key but the
    // shortcuts that run before the conversation handler.
    if super::rewind::handle(app, key, commands) {
        return;
    }
    if !app.queue.expanded && app.queue.editing.is_none() {
        // Only one candidate menu can be up: the slash query and the `@` token
        // are mutually exclusive inside a draft.
        if super::slash::handle(app, key) || super::mention::handle(app, key) {
            return;
        }
    }
    if key.modifiers == KeyModifiers::ALT && jump(app, key.code) {
        return;
    }
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        // A lone press arms the deferred abort; a second press inside the
        // double-tap window opens the rewind picker instead, so pressing Esc
        // twice never interrupts the conversation.
        KeyCode::Esc => app.escape(std::time::Instant::now()),
        KeyCode::PageUp => {
            app.scroll_from_bottom = app
                .scroll_from_bottom
                .saturating_add(usize::from(SCROLL_LINES));
        }
        KeyCode::PageDown => {
            app.scroll_from_bottom = app
                .scroll_from_bottom
                .saturating_sub(usize::from(SCROLL_LINES));
        }
        KeyCode::End if ctrl => app.scroll_from_bottom = 0,
        KeyCode::Enter if key.modifiers == KeyModifiers::ALT => submit(app, commands, true),
        KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => {
            if !app.input_pending() {
                app.input_history.reset();
                app.editor.insert_newline();
            }
        }
        KeyCode::Char('j') if ctrl => {
            if !app.input_pending() {
                app.input_history.reset();
                app.editor.insert_newline();
            }
        }
        KeyCode::Enter => submit(app, commands, false),
        KeyCode::Up
            if key.modifiers.is_empty() && !app.input_pending() && app.queue.editing.is_none() =>
        {
            if app.editor.screen_cursor().row == 0 {
                if app.editor.cursor().1 == 0 || app.input_history.browsing() {
                    if app.input_history.previous(
                        &app.state.items,
                        &mut app.editor,
                        &mut app.pastes,
                        &app.images_dir,
                    ) {
                        app.show_notice("Image file missing", std::time::Instant::now());
                    }
                } else {
                    app.editor.move_cursor(CursorMove::Head);
                }
            } else {
                app.editor.input(key);
            }
        }
        KeyCode::Down
            if key.modifiers.is_empty() && !app.input_pending() && app.queue.editing.is_none() =>
        {
            let before = app.editor.cursor();
            app.editor.input(key);
            if app.editor.cursor() == before
                && app.input_history.browsing()
                && app.input_history.next(
                    &app.state.items,
                    &mut app.editor,
                    &mut app.pastes,
                    &app.images_dir,
                )
            {
                app.show_notice("Image file missing", std::time::Instant::now());
            }
        }
        _ if !app.input_pending() && app.editor.input(key) => app.input_history.reset(),
        _ => {}
    }
}

/// Jump through the transcript: `Alt+Down` returns to the bottom, `Alt+Up`
/// walks back to the previous message. Shared with the activity menu, which
/// keeps every other key for its own lists.
pub(super) fn jump(app: &mut App, code: KeyCode) -> bool {
    match code {
        KeyCode::Down => {
            app.scroll_from_bottom = 0;
            true
        }
        KeyCode::Up => {
            let area = app.message_area;
            if let Some(scroll) = app.cache.jump_to_prev_message(app.scroll_from_bottom, area) {
                app.scroll_from_bottom = scroll;
            }
            true
        }
        _ => false,
    }
}

fn submit(app: &mut App, commands: &mpsc::Sender<Command>, steer: bool) {
    if app.input_pending() {
        return;
    }
    let text = app.editor.expanded_text();
    let attachments = app.editor.attachments();
    if steer {
        let command = if attachments.is_empty() {
            Command::Steer(text.clone())
        } else {
            Command::SteerContent(super::PromptContent {
                text: text.clone(),
                attachments,
            })
        };
        if !text.trim().is_empty() && app.send(commands, command) {
            app.queue.release();
            app.pending_prompt = true;
            app.begin_working();
            app.scroll_from_bottom = 0;
        }
        return;
    }
    // Built-in commands run on their name alone and ignore trailing input;
    // /worktree keeps its arguments because core recognizes it only at the
    // start of the original input.
    let action = super::slash::action(text.trim());
    if matches!(
        action,
        Some(
            SlashAction::Mcp
                | SlashAction::Queued
                | SlashAction::Resume
                | SlashAction::Help
                | SlashAction::Rewind
                | SlashAction::FullAccess
        )
    ) && !app.input_pending()
    {
        let opened = match action {
            Some(SlashAction::Mcp) => {
                super::mcp::toggle(app);
                true
            }
            Some(SlashAction::Queued) => {
                super::tasks::open(app);
                true
            }
            Some(SlashAction::Help) => {
                app.show_help();
                true
            }
            Some(SlashAction::FullAccess) => app.send(commands, Command::ToggleFullAccess),
            Some(SlashAction::Rewind) => super::rewind::open(app),
            _ => list_sessions(app, commands),
        };
        if opened {
            // Consume only the submitted UI command; shortcuts continue to preserve drafts.
            app.editor = super::input::draft();
            app.input_history.reset();
            app.slash = super::slash::Menu::default();
            app.mention = super::mention::Menu::default();
        }
    } else if action == Some(SlashAction::Copy) {
        app.request_output_copy();
    } else if action == Some(SlashAction::New) {
        app.request_session(commands, Command::NewSession);
    } else if (app.busy() || (!app.queue.messages.is_empty() && !app.queue.interrupted()))
        && !matches!(action, Some(SlashAction::Compact | SlashAction::Reload))
    {
        app.enqueue_input();
    } else if app.busy() {
        app.record_error("Generation is running. Wait or press Esc to cancel.".into());
    } else if !text.trim().is_empty() {
        let reload = action == Some(SlashAction::Reload);
        let command = match action {
            Some(SlashAction::Compact) => Command::Compact,
            Some(SlashAction::Reload) => Command::Reload,
            _ if attachments.is_empty() => Command::Prompt(text),
            _ => Command::PromptContent(super::PromptContent { text, attachments }),
        };
        let message = matches!(&command, Command::Prompt(_) | Command::PromptContent(_));
        if app.send(commands, command) {
            if reload {
                app.pending_reload = true;
            } else {
                // A directly sent message starts a user turn even when queued
                // messages are still being held after a manual abort.
                if message {
                    app.queue.release();
                }
                app.pending_prompt = true;
                app.begin_working();
                app.scroll_from_bottom = 0;
            }
        }
    }
}
