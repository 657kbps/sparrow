use super::{App, Command, SCROLL_LINES, Screen};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui_textarea::CursorMove;
use tokio::sync::mpsc;

pub fn handle(app: &mut App, key: KeyEvent, commands: &mpsc::Sender<Command>) -> bool {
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
        KeyCode::Char('h') => {
            app.screen = if matches!(app.screen, Screen::Help { .. }) {
                Screen::Conversation
            } else {
                Screen::Help { scroll: 0 }
            }
        }
        KeyCode::Char('`') if key.modifiers == KeyModifiers::CONTROL => super::mcp::toggle(app),
        KeyCode::Char('p') => {
            app.send(commands, Command::CycleModel);
        }
        KeyCode::Char('n') => app.request_session(commands, Command::NewSession),
        KeyCode::Char('r') => {
            if app.send(commands, Command::ListSessions) {
                app.screen = Screen::Sessions {
                    entries: vec![],
                    selected: 0,
                    loading: true,
                };
            }
        }
        KeyCode::Char('c') => app.request_input_copy(),
        _ => return None,
    }
    Some(false)
}

fn overlay(app: &mut App, code: KeyCode, commands: &mpsc::Sender<Command>) -> bool {
    match &mut app.screen {
        Screen::Help { scroll } => match code {
            KeyCode::Esc => app.screen = Screen::Conversation,
            KeyCode::Up => *scroll = scroll.saturating_sub(1),
            KeyCode::Down => *scroll = scroll.saturating_add(1),
            KeyCode::PageUp => *scroll = scroll.saturating_sub(SCROLL_LINES),
            KeyCode::PageDown => *scroll = scroll.saturating_add(SCROLL_LINES),
            _ => {}
        },
        Screen::Sessions {
            entries, selected, ..
        } => match code {
            KeyCode::Esc => app.screen = Screen::Conversation,
            KeyCode::Up => *selected = selected.saturating_sub(1),
            KeyCode::Down => {
                *selected = selected
                    .saturating_add(1)
                    .min(entries.len().saturating_sub(1))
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
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Esc if app.busy() => {
            app.send(commands, Command::Cancel);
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
        KeyCode::Enter
            if key
                .modifiers
                .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) =>
        {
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
        KeyCode::Enter => submit(app, commands),
        KeyCode::Up if key.modifiers.is_empty() && !app.input_pending() => {
            if app.editor.screen_cursor().row == 0 {
                if app.editor.cursor().1 == 0 || app.input_history.browsing() {
                    app.input_history
                        .previous(&app.state.items, &mut app.editor);
                } else {
                    app.editor.move_cursor(CursorMove::Head);
                }
            } else {
                app.editor.input(key);
            }
        }
        KeyCode::Down if key.modifiers.is_empty() && !app.input_pending() => {
            let before = app.editor.cursor();
            app.editor.input(key);
            if app.editor.cursor() == before && app.input_history.browsing() {
                app.input_history.next(&app.state.items, &mut app.editor);
            }
        }
        _ if !app.input_pending() && app.editor.input(key) => app.input_history.reset(),
        _ => {}
    }
}

fn submit(app: &mut App, commands: &mpsc::Sender<Command>) {
    let text = app.editor.lines().join("\n");
    if text.trim() == "/new" {
        app.request_session(commands, Command::NewSession);
    } else if app.busy() {
        app.record_error("Generation is running. Wait or press Esc to cancel.".into());
    } else if !text.trim().is_empty() {
        let reload = text.trim() == "/reload";
        let command = match text.trim() {
            "/compact" => Command::Compact,
            "/reload" => Command::Reload,
            _ => Command::Prompt(text),
        };
        if app.send(commands, command) {
            if reload {
                app.pending_reload = true;
            } else {
                app.pending_prompt = true;
                app.scroll_from_bottom = 0;
            }
        }
    }
}
