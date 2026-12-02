use super::{
    App, Command, display,
    message_layout::{Join, MessageLayout, Wraps},
    theme::{Role, Theme},
};
use crate::core::auth::{LoginEvent, LoginMethod};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    text::{Line, Text},
    widgets::{Block, Paragraph},
};
use tokio::sync::mpsc;

pub(super) enum Phase {
    Provider,
    Starting,
    Device { url: String, code: String },
    Finished(String),
}
pub(super) struct Dialog {
    pub id: uuid::Uuid,
    pub phase: Phase,
    scroll: u16,
    rows: u16,
    max_scroll: u16,
}
impl Default for Dialog {
    fn default() -> Self {
        Self {
            id: uuid::Uuid::new_v4(),
            phase: Phase::Provider,
            scroll: 0,
            rows: 0,
            max_scroll: 0,
        }
    }
}
pub(super) fn open(app: &mut App) {
    app.close_queue();
    app.rewind = None;
    app.selection.clear();
    app.login = Some(Dialog::default());
}
pub(super) fn update(app: &mut App, event: LoginEvent) {
    let Some(dialog) = &mut app.login else {
        return;
    };
    if !matches!(dialog.phase, Phase::Starting | Phase::Device { .. }) {
        return;
    }
    dialog.scroll = 0;
    dialog.max_scroll = 0;
    dialog.phase = match event {
        LoginEvent::DeviceCode { url, code } => Phase::Device { url, code },
        LoginEvent::Complete => Phase::Finished("ChatGPT login successful".into()),
        LoginEvent::Error(error) => Phase::Finished(format!(
            "Login failed: {}",
            super::markdown::sanitize(&error)
        )),
    };
}
pub(super) fn handle(app: &mut App, key: KeyEvent, commands: &mpsc::Sender<Command>) -> bool {
    if key.code == KeyCode::Char('d') && key.modifiers.contains(KeyModifiers::CONTROL) {
        return super::keyboard::request_exit(app, key);
    }
    if key.code == KeyCode::Esc
        || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL))
    {
        let Some(id) = app.login.as_ref().map(|dialog| dialog.id) else {
            return false;
        };
        if app.send(commands, Command::CancelLogin(id)) {
            app.login = None;
        }
        return false;
    }
    let Some(dialog) = &mut app.login else {
        return false;
    };
    match key.code {
        KeyCode::PageUp => dialog.scroll = dialog.scroll.saturating_sub(dialog.rows.max(1)),
        KeyCode::PageDown => {
            dialog.scroll = dialog
                .scroll
                .saturating_add(dialog.rows.max(1))
                .min(dialog.max_scroll);
        }
        KeyCode::Enter => match dialog.phase {
            Phase::Provider => {
                let id = dialog.id;
                if app.send(
                    commands,
                    Command::Login {
                        id,
                        method: LoginMethod::DeviceCode,
                    },
                ) && let Some(dialog) = app.login.as_mut()
                {
                    dialog.phase = Phase::Starting;
                }
            }
            Phase::Finished(_) => app.login = None,
            _ => {}
        },
        KeyCode::Char('c') if key.modifiers.is_empty() => {
            if let Phase::Device { code, .. } = &dialog.phase {
                app.clipboard = Some(code.clone());
            }
        }
        KeyCode::Char('u') if key.modifiers == KeyModifiers::ALT => {
            if let Phase::Device { url, .. } = &dialog.phase {
                app.clipboard = Some(url.clone());
            }
        }
        _ => {}
    }
    false
}
pub(super) fn render(frame: &mut Frame, app: &mut App) -> (Rect, Wraps) {
    let area = frame.area();
    let Some(dialog) = app.login.as_mut() else {
        return (area, Vec::new());
    };
    frame.render_widget(Block::default().style(Theme::text()), area);
    let (lines, hint) = match &dialog.phase {
        Phase::Provider => (
            vec![Line::styled(
                format!(
                    "  {}  ",
                    display::list_row("ChatGPT - Device Code", "", area.width.saturating_sub(4))
                ),
                Theme::selected(),
            )],
            "Enter: sign in  Esc: cancel",
        ),
        Phase::Starting => (
            vec![Line::styled("  Connecting...", Theme::muted())],
            "Esc: cancel",
        ),
        Phase::Device { url, code } => (
            vec![
                Line::from("  Open URL and enter code:"),
                Line::from(format!("  {url}")),
                Line::styled(format!("  {code}"), Theme::on(Role::Accent, Role::Surface)),
                Line::styled("  Waiting for authorization...", Theme::muted()),
            ],
            "C: copy code  Alt+U: copy URL  PageUp/PageDown: scroll  Esc: cancel",
        ),
        Phase::Finished(message) => (
            vec![Line::from(format!("  {message}"))],
            "Enter / Esc: return",
        ),
    };
    let hint = display::hint_lines(hint, area.width);
    let parts = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(hint.len() as u16),
    ])
    .split(area);
    frame.render_widget(Paragraph::new("  [ Login ]").style(Theme::text()), parts[0]);
    let layout = MessageLayout::new(Text::from(lines), parts[1].width);
    dialog.rows = parts[1].height;
    dialog.max_scroll = layout
        .lines
        .len()
        .saturating_sub(usize::from(dialog.rows))
        .min(usize::from(u16::MAX)) as u16;
    dialog.scroll = dialog.scroll.min(dialog.max_scroll);
    let wraps = layout
        .joins
        .iter()
        .skip(usize::from(dialog.scroll))
        .take(usize::from(dialog.rows))
        .enumerate()
        .filter_map(|(row, &join)| (join != Join::Hard).then_some((parts[1].y + row as u16, join)))
        .collect();
    frame.render_widget(
        Paragraph::new(layout.lines)
            .style(Theme::text())
            .scroll((dialog.scroll, 0)),
        parts[1],
    );
    frame.render_widget(
        Paragraph::new(
            hint.into_iter()
                .map(|line| Line::styled(line, Theme::muted()))
                .collect::<Vec<_>>(),
        )
        .style(Theme::muted()),
        parts[3],
    );
    (parts[1], wraps)
}

#[cfg(test)]
#[path = "login_test.rs"]
mod tests;
