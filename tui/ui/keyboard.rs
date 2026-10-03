use super::{App, Command, Screen};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use tokio::sync::mpsc;

pub fn handle(app: &mut App, key: KeyEvent, commands: &mpsc::Sender<Command>) -> bool {
    if app.state.permission_request.is_some() {
        if key.kind == KeyEventKind::Repeat && app.permission.reason.is_none() {
            return false;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('c' | 'd'))
        {
            return shortcut(app, key, commands).unwrap_or(false);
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
        KeyCode::Char('c') => {
            if app.busy() {
                app.send(commands, Command::Cancel);
            }
        }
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
            KeyCode::PageUp => *scroll = scroll.saturating_sub(10),
            KeyCode::PageDown => *scroll = scroll.saturating_add(10),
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
        KeyCode::PageUp => app.scroll_from_bottom = app.scroll_from_bottom.saturating_add(10),
        KeyCode::PageDown => app.scroll_from_bottom = app.scroll_from_bottom.saturating_sub(10),
        KeyCode::End if ctrl => app.scroll_from_bottom = 0,
        KeyCode::Enter
            if key
                .modifiers
                .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) =>
        {
            if !app.input_pending() {
                app.editor.insert_newline();
            }
        }
        KeyCode::Char('j') if ctrl => {
            if !app.input_pending() {
                app.editor.insert_newline();
            }
        }
        KeyCode::Enter => submit(app, commands),
        _ if !app.input_pending() => {
            app.editor.input(key);
        }
        _ => {}
    }
}

fn submit(app: &mut App, commands: &mpsc::Sender<Command>) {
    let text = app.editor.lines().join("\n");
    if text.trim() == "/new" {
        app.request_session(commands, Command::NewSession);
    } else if app.busy() {
        app.record_error("Generation is running. Wait or press Esc to cancel.".into());
    } else if !text.trim().is_empty() && app.send(commands, Command::Prompt(text)) {
        app.pending_prompt = true;
        app.scroll_from_bottom = 0;
    }
}
