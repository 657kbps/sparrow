use super::{
    App, Command, HORIZONTAL_PADDING, input, markdown,
    theme::{Role, Theme},
};
use crate::protocol::{PermissionDecision, PermissionRequest};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Margin, Position, Rect},
    style::{Modifier, Style},
    text::{Line, Text},
    widgets::{Block, Clear, Paragraph, Wrap},
};
use ratatui_textarea::TextArea;
use tokio::sync::mpsc;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum Choice {
    #[default]
    Yes,
    FullAccess,
    No,
    Reason,
}

const CHOICES: [Choice; 4] = [Choice::Yes, Choice::FullAccess, Choice::No, Choice::Reason];

impl Choice {
    fn letter(self) -> char {
        match self {
            Self::Yes => 'y',
            Self::FullAccess => 'f',
            Self::No => 'n',
            Self::Reason => 'r',
        }
    }
}

#[derive(Default)]
pub(super) struct Dialog {
    pub selected: Choice,
    pub armed: Option<Choice>,
    pub pending: bool,
    pub scroll: u16,
    pub details_height: u16,
    pub reason: Option<TextArea<'static>>,
    pub reason_error: bool,
    pub area: Rect,
}

pub(super) fn handle(app: &mut App, key: KeyEvent, commands: &mpsc::Sender<Command>) {
    if app.permission.pending {
        return;
    }
    if let Some(editor) = &mut app.permission.reason {
        match key.code {
            KeyCode::Esc => {
                app.permission.reason = None;
                app.permission.reason_error = false;
            }
            KeyCode::Enter
                if key
                    .modifiers
                    .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) =>
            {
                editor.insert_newline();
            }
            KeyCode::Enter => {
                let reason = editor.lines().join("\n").trim().to_owned();
                if reason.is_empty() || reason.encode_utf16().count() > 4000 {
                    app.permission.reason_error = true;
                } else {
                    submit(app, PermissionDecision::Deny, Some(reason), commands);
                }
            }
            KeyCode::Char('j') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                editor.insert_newline();
            }
            _ => {
                editor.input(key);
                app.permission.reason_error = false;
            }
        }
        return;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        return;
    }
    match key.code {
        KeyCode::Up | KeyCode::Down => {
            let index = CHOICES
                .iter()
                .position(|choice| *choice == app.permission.selected)
                .unwrap();
            let next = if key.code == KeyCode::Up {
                (index + 3) % 4
            } else {
                (index + 1) % 4
            };
            app.permission.selected = CHOICES[next];
            app.permission.armed = None;
        }
        KeyCode::PageUp => {
            let step = app
                .permission
                .details_height
                .saturating_sub(1)
                .clamp(1, super::SCROLL_LINES);
            app.permission.scroll = app.permission.scroll.saturating_sub(step);
        }
        KeyCode::PageDown => {
            let step = app
                .permission
                .details_height
                .saturating_sub(1)
                .clamp(1, super::SCROLL_LINES);
            app.permission.scroll = app.permission.scroll.saturating_add(step);
        }
        KeyCode::Esc => submit(app, PermissionDecision::Deny, None, commands),
        KeyCode::Enter => activate(app, app.permission.selected, commands),
        KeyCode::Char(letter) => {
            if let Some(choice) = CHOICES
                .iter()
                .find(|choice| choice.letter() == letter)
                .copied()
            {
                if app.permission.armed == Some(choice) {
                    activate(app, choice, commands);
                } else {
                    app.permission.selected = choice;
                    app.permission.armed = Some(choice);
                }
            } else {
                app.permission.armed = None;
            }
        }
        _ => app.permission.armed = None,
    }
}

fn activate(app: &mut App, choice: Choice, commands: &mpsc::Sender<Command>) {
    app.permission.armed = None;
    match choice {
        Choice::Yes => submit(app, PermissionDecision::AllowOnce, None, commands),
        Choice::FullAccess => submit(app, PermissionDecision::AllowSession, None, commands),
        Choice::No => submit(app, PermissionDecision::Deny, None, commands),
        Choice::Reason => {
            let mut editor = input::editor();
            editor.set_block(Block::default().style(Theme::panel()));
            app.permission.reason = Some(editor);
            app.permission.reason_error = false;
        }
    }
}

fn submit(
    app: &mut App,
    decision: PermissionDecision,
    reason: Option<String>,
    commands: &mpsc::Sender<Command>,
) {
    let Some(request) = &app.state.permission_request else {
        return;
    };
    let id = request.id.clone();
    if app.send(
        commands,
        Command::RespondPermission {
            id,
            decision,
            reason,
        },
    ) {
        app.permission.pending = true;
        app.permission.armed = None;
        app.permission.area = Rect::default();
        app.selection.clear();
    }
}

/// Widest field label, so every colon in the detail block lines up.
const FIELD_WIDTH: usize = "subagent".len();
/// One operation may not push the choices off screen: show three rows at most.
const INPUT_ROWS: usize = 3;

fn field(label: &str, value: &str) -> String {
    let label = format!("{label:<FIELD_WIDTH$}");
    format!("{label}: {}", markdown::sanitize(value))
}

fn wrapped_rows(text: &str, width: u16) -> usize {
    Paragraph::new(text.to_owned())
        .wrap(Wrap { trim: false })
        .line_count(width.max(1))
}

/// The operation input gets three wrapped rows; cut the rest at a grapheme
/// boundary and mark it, keeping the label on the first row.
fn input_text(input: &str, width: u16) -> String {
    let text = field("input", input);
    if wrapped_rows(&text, width) <= INPUT_ROWS {
        return text;
    }
    let boundary = |count: usize| {
        text.grapheme_indices(true)
            .nth(count)
            .map_or(text.len(), |(index, _)| index)
    };
    let (mut low, mut high) = (0, text.graphemes(true).count());
    while low < high {
        let middle = low + (high - low).div_ceil(2);
        let candidate = format!("{}…", &text[..boundary(middle)]);
        if wrapped_rows(&candidate, width) <= INPUT_ROWS {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    format!("{}…", &text[..boundary(low)])
}

fn details(request: &PermissionRequest, width: u16) -> Text<'static> {
    let mut lines = Vec::new();
    // The reason for crossing the sandbox boundary is the first thing to read;
    // a blank row separates it from the operation it applies to.
    if let Some(justification) = &request.justification {
        let justification = markdown::sanitize(justification);
        if !justification.trim().is_empty() {
            let style = Theme::on(Role::Warning, Role::Input);
            lines.extend(
                justification
                    .lines()
                    .map(|line| Line::styled(line.to_owned(), style)),
            );
            lines.push(Line::from(""));
        }
    }
    lines.push(Line::from(field("tool", &request.tool)));
    if let Some(agent) = &request.agent_id {
        lines.push(Line::from(field("subagent", agent)));
    }
    // The raw operation is the whole story now: one approval covers exactly this
    // request, while opting into Full Access is a separate session-wide choice.
    lines.extend(Text::from(input_text(&request.input, width)).lines);
    Text::from(lines)
}

fn full_access_label() -> &'static str {
    "Yes, enable full access for this session"
}

/// Matches the selected slash menu row: a bright band with dark text.
fn selected_style() -> Style {
    Theme::selected()
}

fn options(app: &App) -> Text<'static> {
    let labels = [
        "Yes".to_owned(),
        full_access_label().to_owned(),
        "No".to_owned(),
        "No, provide reason".to_owned(),
    ];
    let mut lines: Vec<Line<'static>> = CHOICES
        .iter()
        .zip(labels)
        .map(|(choice, label)| {
            let text = format!("({}) {}", choice.letter(), markdown::sanitize(&label));
            if app.permission.selected == *choice {
                Line::styled(text, selected_style())
            } else {
                Line::styled(text, Theme::panel())
            }
        })
        .collect();
    lines.push(Line::from(""));
    Text::from(lines)
}

fn hint(app: &App) -> String {
    if app.permission.reason_error {
        "Enter a reason (1–4000 characters) · Esc back".into()
    } else if app.permission.reason.is_some() {
        "Enter deny with reason · Shift+Enter newline · Esc back".into()
    } else if let Some(choice) = app.permission.armed {
        format!(
            "Press {} again or Enter to confirm · Esc deny",
            choice.letter()
        )
    } else {
        "↑/↓ move · Enter confirm · Esc deny\nPgUp/PgDn or mouse wheel: view details · Ctrl+C: cancel".into()
    }
}

pub(super) struct PermissionLayout {
    pub area: Rect,
    inner: Rect,
    details: Paragraph<'static>,
    options: Text<'static>,
    hint: Paragraph<'static>,
    action_height: u16,
    hint_height: u16,
}

impl PermissionLayout {
    pub fn new(app: &App, bounds: Rect, minimum_height: u16) -> Self {
        let request = app
            .state
            .permission_request
            .as_ref()
            .expect("permission request required");
        let width = bounds.width.saturating_sub(HORIZONTAL_PADDING * 2).max(1);
        let details = Paragraph::new(details(request, width)).wrap(Wrap { trim: false });
        let options = options(app);
        let action_height = if let Some(reason) = &app.permission.reason {
            Paragraph::new(reason.lines().join("\n"))
                .wrap(Wrap { trim: false })
                .line_count(width)
                .clamp(1, 4)
                + 2
        } else {
            Paragraph::new(options.clone())
                .wrap(Wrap { trim: false })
                .line_count(width)
        };
        let hint = Paragraph::new(hint(app)).wrap(Wrap { trim: false });
        let hint_height = hint.line_count(width);
        let desired = 2 + details.line_count(width) + action_height + hint_height + 3;
        let directory_height = u16::from(bounds.height > 1);
        let available = bounds.height.saturating_sub(directory_height);
        let maximum = available.saturating_sub(u16::from(available > 1));
        let height = desired
            .max(usize::from(minimum_height))
            .min(usize::from(maximum)) as u16;
        let area = Rect::new(
            bounds.x,
            bounds.bottom().saturating_sub(directory_height + height),
            bounds.width,
            height,
        );
        let inner = area.inner(Margin::new(
            HORIZONTAL_PADDING.min(area.width / 2),
            u16::from(height >= 8),
        ));
        let hint_height = hint_height
            .min(usize::from(inner.height / 3))
            .max(usize::from(inner.height > 1)) as u16;
        let title_height = 1 + u16::from(inner.height >= 8);
        // Keep a details row even when the options themselves need scrolling.
        let action_height = action_height.min(usize::from(
            inner.height.saturating_sub(hint_height + title_height + 1),
        )) as u16;
        Self {
            area,
            inner,
            details,
            options,
            hint,
            action_height,
            hint_height,
        }
    }

    pub fn selectable(&self) -> Rect {
        self.inner
    }

    pub fn draw(self, frame: &mut Frame, app: &mut App) -> Option<Position> {
        app.permission.area = self.area;
        frame.render_widget(Clear, self.area);
        frame.render_widget(Block::default().style(Theme::panel()), self.area);
        let parts = Layout::vertical([
            Constraint::Length(1 + u16::from(self.inner.height >= 8)),
            Constraint::Min(0),
            Constraint::Length(self.action_height),
            Constraint::Length(self.hint_height),
        ])
        .split(self.inner);
        frame.render_widget(
            Paragraph::new("Permission Required")
                .style(Theme::on(Role::Accent, Role::Input).add_modifier(Modifier::BOLD)),
            parts[0],
        );
        app.permission.details_height = parts[1].height;
        let maximum = self
            .details
            .line_count(parts[1].width.max(1))
            .saturating_sub(usize::from(parts[1].height));
        app.permission.scroll = usize::from(app.permission.scroll)
            .min(maximum)
            .min(u16::MAX as usize) as u16;
        frame.render_widget(
            self.details
                .style(Theme::panel())
                .scroll((app.permission.scroll, 0)),
            parts[1],
        );
        let cursor = if let Some(reason) = &app.permission.reason {
            let rows =
                Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).split(parts[2]);
            frame.render_widget(Paragraph::new("Reason").style(Theme::muted()), rows[0]);
            frame.render_widget(reason, rows[1]);
            input::cursor_position(reason, rows[1])
        } else {
            let selected = CHOICES
                .iter()
                .position(|choice| *choice == app.permission.selected)
                .unwrap();
            let width = parts[2].width.max(1);
            let heights: Vec<usize> = self
                .options
                .lines
                .iter()
                .map(|line| {
                    Paragraph::new(line.clone())
                        .wrap(Wrap { trim: false })
                        .line_count(width)
                })
                .collect();
            let rows_before: usize = heights[..selected].iter().sum();
            let total: usize = heights.iter().sum();
            let maximum = total.saturating_sub(usize::from(parts[2].height));
            let offset = rows_before.min(maximum).min(u16::MAX as usize) as u16;
            // Each option owns its rows like a slash menu entry: the selection is a
            // full-width highlight band instead of a left arrow marker.
            let mut top = i64::from(parts[2].y) - i64::from(offset);
            for (index, line) in self.options.lines.iter().enumerate() {
                let bottom = top + heights[index] as i64;
                let visible_top = top.max(i64::from(parts[2].y));
                let visible_bottom = bottom.min(i64::from(parts[2].bottom()));
                if visible_bottom > visible_top {
                    let rows = (visible_bottom - visible_top) as u16;
                    let style = if index == selected {
                        selected_style()
                    } else {
                        Theme::panel()
                    };
                    frame.render_widget(
                        Block::default().style(style),
                        Rect::new(self.area.x, visible_top as u16, self.area.width, rows),
                    );
                    frame.render_widget(
                        Paragraph::new(line.clone())
                            .wrap(Wrap { trim: false })
                            .scroll(((visible_top - top) as u16, 0)),
                        Rect::new(parts[2].x, visible_top as u16, parts[2].width, rows),
                    );
                }
                top = bottom;
            }
            None
        };
        frame.render_widget(self.hint.style(Theme::muted()), parts[3]);
        if self.area.height >= 8 {
            input::draw_edge(
                frame,
                Rect::new(self.area.x, self.area.bottom() - 1, self.area.width, 1),
                "▀",
            );
        }
        cursor
    }
}
