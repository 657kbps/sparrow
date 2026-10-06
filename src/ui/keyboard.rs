use super::{App, Command, SCROLL_LINES, Screen, slash::Action as SlashAction};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui_textarea::CursorMove;
use tokio::sync::mpsc;

pub fn handle(app: &mut App, key: KeyEvent, commands: &mpsc::Sender<Command>) -> bool {
    if app.worktree_creation().is_some() {
        if key.code == KeyCode::Esc {
            app.send(commands, Command::Cancel);
        }
        return key.code == KeyCode::Char('d') && key.modifiers.contains(KeyModifiers::CONTROL);
    }
    // Queue navigation takes precedence over history, submission and permission keys.
    if matches!(app.screen, Screen::Conversation) {
        if key.code == KeyCode::Char('o') && key.modifiers == KeyModifiers::CONTROL {
            app.toggle_queue();
            return false;
        }
        if app.queue.expanded {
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
            return key.code == KeyCode::Char('d') && key.modifiers.contains(KeyModifiers::CONTROL);
        }
    }
    // Legacy queue controls also work while a tool is waiting for permission.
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
                KeyCode::Char('d') => return true,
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

fn shortcut(app: &mut App, key: KeyEvent, commands: &mpsc::Sender<Command>) -> Option<bool> {
    match key.code {
        KeyCode::Char('d') => return Some(true),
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
                let page = (*rows).max(1) as isize;
                let count = entries.len() as isize;
                let last = count.saturating_sub(1);
                // The row the selection sits on in the viewport.
                let offset = *selected as isize - *scroll as isize;
                let flipped = *scroll as isize
                    + if code == KeyCode::PageDown {
                        page
                    } else {
                        -page
                    };
                if (0..count).contains(&(flipped + offset)) {
                    // The row still holds an entry after the flip: the view moves
                    // a page and the selection rides along on the same row.
                    *scroll = flipped.clamp(0, count.saturating_sub(*rows as isize)) as usize;
                    *selected = (*scroll as isize + offset).clamp(0, last) as usize;
                } else {
                    // The flip would leave the row without an entry: take the
                    // nearest one instead.
                    *selected = (flipped + offset).clamp(0, last) as usize;
                }
            }
            KeyCode::Home => *selected = 0,
            KeyCode::End => *selected = entries.len().saturating_sub(1),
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
    if !app.queue.expanded && app.queue.editing.is_none() && super::slash::handle(app, key) {
        return;
    }
    if key.modifiers == KeyModifiers::ALT && jump(app, key.code) {
        return;
    }
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Esc if app.busy() => {
            // The warning band reports the abort only once the command is queued,
            // generation was running, and nothing queued takes over immediately.
            // An auto-sent queue message would otherwise flash the warning first.
            if app.send(commands, Command::Cancel)
                && app.state.busy
                && app.queue.messages.is_empty()
            {
                app.working.abort();
            }
        }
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
                    app.input_history
                        .previous(&app.state.items, &mut app.editor, &mut app.pastes);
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
            if app.editor.cursor() == before && app.input_history.browsing() {
                app.input_history
                    .next(&app.state.items, &mut app.editor, &mut app.pastes);
            }
        }
        _ if !app.input_pending() && app.editor.input(key) => app.input_history.reset(),
        _ => {}
    }
}

fn jump(app: &mut App, code: KeyCode) -> bool {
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
    if steer {
        if !text.trim().is_empty() && app.send(commands, Command::Steer(text)) {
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
        Some(SlashAction::Mcp | SlashAction::Resume | SlashAction::Help)
    ) && !app.input_pending()
    {
        let opened = match action {
            Some(SlashAction::Mcp) => {
                super::mcp::toggle(app);
                true
            }
            Some(SlashAction::Help) => {
                app.show_help();
                true
            }
            _ => list_sessions(app, commands),
        };
        if opened {
            // Consume only the submitted UI command; shortcuts continue to preserve drafts.
            app.editor = super::input::draft();
            app.input_history.reset();
            app.slash = super::slash::Menu::default();
        }
    } else if action == Some(SlashAction::New) {
        app.request_session(commands, Command::NewSession);
    } else if (app.busy() || !app.queue.messages.is_empty())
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
            _ => Command::Prompt(text),
        };
        if app.send(commands, command) {
            if reload {
                app.pending_reload = true;
            } else {
                app.pending_prompt = true;
                app.begin_working();
                app.scroll_from_bottom = 0;
            }
        }
    }
}
