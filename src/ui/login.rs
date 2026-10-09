use super::{App, Command, theme::Theme};
use crate::core::auth::{LoginEvent, LoginMethod};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position},
    text::Line,
    widgets::{Block, Paragraph, Wrap},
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
}
impl Default for Dialog {
    fn default() -> Self {
        Self {
            id: uuid::Uuid::new_v4(),
            phase: Phase::Provider,
            scroll: 0,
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
        return true;
    }
    if key.code == KeyCode::Esc
        || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL))
    {
        let id = app.login.as_ref().expect("Open login dialog").id;
        if app.send(commands, Command::CancelLogin(id)) {
            app.login = None;
        }
        return false;
    }
    let Some(dialog) = &mut app.login else {
        return false;
    };
    match key.code {
        KeyCode::PageUp => dialog.scroll = dialog.scroll.saturating_sub(5),
        KeyCode::PageDown => dialog.scroll = dialog.scroll.saturating_add(5),
        KeyCode::Enter => match dialog.phase {
            Phase::Provider => {
                let id = dialog.id;
                if app.send(
                    commands,
                    Command::Login {
                        id,
                        method: LoginMethod::DeviceCode,
                    },
                ) {
                    app.login.as_mut().unwrap().phase = Phase::Starting;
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
pub(super) fn render(frame: &mut Frame, app: &mut App) -> Option<Position> {
    let dialog = app.login.as_mut()?;
    let area = frame.area();
    frame.render_widget(Block::default().style(Theme::text()), area);
    let parts = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(2),
    ])
    .split(area);
    frame.render_widget(
        Paragraph::new("  [ Login — ChatGPT ]").style(Theme::text()),
        parts[0],
    );
    let (lines, hint) = match &dialog.phase {
        Phase::Provider => (
            vec![
                Line::styled("  ChatGPT subscription — Device code", Theme::selected()),
                Line::from("  OpenAI API keys are configured separately in models.json."),
            ],
            "Enter: sign in  Esc: cancel",
        ),
        Phase::Starting => (
            vec![Line::from("  Waiting for OpenAI authentication...")],
            "Esc: cancel",
        ),
        Phase::Device { url, code } => (
            vec![
                Line::from("  Open this URL and enter the code:"),
                Line::from(url.clone()),
                Line::styled(format!("  {code}"), Theme::selected()),
                Line::from("  Waiting for authorization (expires in 15 minutes)..."),
            ],
            "C: copy code  Alt+U: copy URL  PageUp/Down: scroll  Esc: cancel",
        ),
        Phase::Finished(message) => (
            vec![Line::from(format!("  {message}"))],
            "Enter / Esc: return",
        ),
    };
    let paragraph = Paragraph::new(lines)
        .style(Theme::text())
        .wrap(Wrap { trim: false });
    dialog.scroll = dialog.scroll.min(
        paragraph
            .line_count(parts[1].width)
            .saturating_sub(usize::from(parts[1].height)) as u16,
    );
    frame.render_widget(paragraph.scroll((dialog.scroll, 0)), parts[1]);
    frame.render_widget(
        Paragraph::new(hint)
            .style(Theme::muted())
            .wrap(Wrap { trim: false }),
        parts[2],
    );
    None
}

#[cfg(test)]
#[path = "login_test.rs"]
mod tests;
