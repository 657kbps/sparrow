use super::{
    App, Command, HORIZONTAL_PADDING, Screen, display, markdown,
    theme::{Role, Theme},
};
use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::{Margin, Rect},
    style::Modifier,
    text::{Line, Text},
    widgets::{Block, Clear, Paragraph},
};
use tokio::sync::mpsc;
use unicode_width::UnicodeWidthStr;

const HINT: &str = "↑/↓ move · Enter confirm · Esc cancel";
const OPTIONS: [&str; 2] = ["(y) Yes", "(n) No"];
/// Content rows before the option rows inside the dialog.
const OPTIONS_ROW: u16 = 5;
/// Widest the dialog grows; long titles are ellipsized to fit it.
pub(super) const MAX_WIDTH: u16 = 64;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Choice {
    Yes,
    No,
}

/// The centered confirmation the sessions list opens with the Delete key.
pub(super) struct Confirm {
    pub(super) id: String,
    title: String,
    pub(super) choice: Choice,
    /// Screen rectangle of the dialog, filled while drawing for hit tests.
    pub(super) area: Rect,
}

impl Confirm {
    pub(super) fn new(id: String, title: String) -> Self {
        Self {
            id,
            title,
            choice: Choice::Yes,
            area: Rect::default(),
        }
    }
}

pub(super) fn handle(app: &mut App, code: KeyCode, commands: &mpsc::Sender<Command>) {
    let Some(confirm) = &app.confirm else {
        return;
    };
    let choice = confirm.choice;
    match code {
        KeyCode::Esc | KeyCode::Char('n' | 'N') => app.confirm = None,
        KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right | KeyCode::Tab => {
            if let Some(confirm) = &mut app.confirm {
                confirm.choice = match choice {
                    Choice::Yes => Choice::No,
                    Choice::No => Choice::Yes,
                };
            }
        }
        KeyCode::Char('y' | 'Y') => accept(app, commands),
        KeyCode::Enter if choice == Choice::Yes => accept(app, commands),
        KeyCode::Enter => app.confirm = None,
        _ => {}
    }
}

fn accept(app: &mut App, commands: &mpsc::Sender<Command>) {
    let Some(confirm) = app.confirm.take() else {
        return;
    };
    if app.state.busy || app.input_pending() {
        app.record_error("Wait for the current operation or cancel generation first.".into());
        return;
    }
    if let Screen::Sessions {
        entries, selected, ..
    } = &mut app.screen
        && let Some(index) = entries.iter().position(|entry| entry.id == confirm.id)
    {
        entries.remove(index);
        // The next entry takes the row, or the new last one when the
        // deleted entry sat at the end of the list.
        *selected = (*selected).min(entries.len().saturating_sub(1));
    }
    if app.send(commands, Command::DeleteSession(confirm.id.clone())) {
        // Keep filtering the entry until a snapshot confirms the deletion;
        // the delete responses of other sessions may still list it.
        app.pending_delete.insert(confirm.id);
    }
}

pub(super) fn render(frame: &mut Frame, app: &mut App, area: Rect) {
    let Some(confirm) = &app.confirm else {
        return;
    };
    let title = markdown::sanitize(&confirm.title)
        .lines()
        .next()
        .unwrap_or("New session")
        .to_owned();
    let quoted = format!("\"{title}\"");
    let width = ["Delete session?", quoted.as_str(), "This cannot be undone."]
        .into_iter()
        .chain(OPTIONS)
        .chain([HINT])
        .map(UnicodeWidthStr::width)
        .max()
        .unwrap_or(0)
        .saturating_add(usize::from(HORIZONTAL_PADDING) * 2)
        .min(usize::from(area.width.clamp(1, MAX_WIDTH))) as u16;
    let height = 11u16.min(area.height);
    let dialog = Rect::new(
        area.x + area.width.saturating_sub(width) / 2,
        area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    );
    let choice = confirm.choice;
    if let Some(confirm) = &mut app.confirm {
        confirm.area = dialog;
    }
    frame.render_widget(Clear, dialog);
    frame.render_widget(Block::default().style(Theme::panel()), dialog);
    let inner = dialog.inner(Margin::new(
        HORIZONTAL_PADDING.min(dialog.width / 2),
        1u16.min(dialog.height / 2),
    ));
    // Each option owns its row like a permission choice: the selection is a
    // full-width highlight band instead of a marker next to the label.
    for (index, selected) in [choice == Choice::Yes, choice == Choice::No]
        .into_iter()
        .enumerate()
    {
        let y = inner.y + OPTIONS_ROW + index as u16;
        if selected && y < inner.bottom() {
            frame.render_widget(
                Block::default().style(Theme::selected()),
                Rect::new(dialog.x, y, dialog.width, 1),
            );
        }
    }
    let fit = |line: &str| display::ellipsis(line, usize::from(inner.width));
    let option = |label: &str, selected: bool| {
        Line::styled(
            fit(label),
            if selected {
                Theme::selected()
            } else {
                Theme::panel()
            },
        )
    };
    let lines = vec![
        Line::styled(
            fit("Delete session?"),
            Theme::on(Role::Accent, Role::Input).add_modifier(Modifier::BOLD),
        ),
        Line::from(""),
        Line::styled(fit(&quoted), Theme::panel()),
        Line::styled(
            fit("This cannot be undone."),
            Theme::on(Role::Warning, Role::Input),
        ),
        Line::from(""),
        option(OPTIONS[0], choice == Choice::Yes),
        option(OPTIONS[1], choice == Choice::No),
        Line::from(""),
        Line::styled(fit(HINT), Theme::muted()),
    ];
    frame.render_widget(Paragraph::new(Text::from(lines)), inner);
    // A covered double-width glyph would keep spilling over the dialog edge
    // just like the Copied toast: clean the split column before presenting.
    let buffer = frame.buffer_mut();
    for y in dialog.y..dialog.bottom() {
        super::render::erase_split_wide_symbol(buffer, dialog.x, y);
    }
}
