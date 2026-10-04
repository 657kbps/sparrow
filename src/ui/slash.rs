use super::{App, Screen, input::draft as editor, theme::Theme};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    Frame,
    layout::{Alignment, Margin, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Worktree,
    New,
    Compact,
    Reload,
    Mcp,
    Resume,
    Help,
}

pub(super) struct SlashCommand {
    pub name: &'static str,
    description: &'static str,
    shortcut: Option<&'static str>,
    action: Action,
}

const COMMANDS: &[SlashCommand] = &[
    SlashCommand {
        name: "/worktree",
        description: "Create a worktree for a task",
        shortcut: None,
        action: Action::Worktree,
    },
    SlashCommand {
        name: "/help",
        description: "Show keyboard shortcuts",
        shortcut: None,
        action: Action::Help,
    },
    SlashCommand {
        name: "/new",
        description: "Start a new session",
        shortcut: None,
        action: Action::New,
    },
    SlashCommand {
        name: "/compact",
        description: "Summarize earlier context",
        shortcut: None,
        action: Action::Compact,
    },
    SlashCommand {
        name: "/reload",
        description: "Reload configuration and instructions",
        shortcut: None,
        action: Action::Reload,
    },
    SlashCommand {
        name: "/mcp",
        description: "Open MCP servers",
        shortcut: Some("Ctrl+`"),
        action: Action::Mcp,
    },
    SlashCommand {
        name: "/resume",
        description: "Resume a saved session",
        shortcut: Some("Ctrl+R"),
        action: Action::Resume,
    },
];

pub(super) fn action(text: &str) -> Option<Action> {
    COMMANDS
        .iter()
        .find(|entry| entry.name == text)
        .map(|entry| entry.action)
}

#[derive(Default)]
pub(super) struct Menu {
    query: Option<String>,
    selected: usize,
    dismissed: bool,
}

impl Menu {
    pub fn sync(&mut self, editor: &ratatui_textarea::TextArea<'_>) {
        let query = editor.lines().first().filter(|text| {
            editor.lines().len() == 1
                && text.starts_with('/')
                && !text.chars().any(char::is_whitespace)
                && editor.cursor() == (0, text.chars().count())
        });
        if query.map(String::as_str) != self.query.as_deref() {
            self.query = query.cloned();
            self.selected = 0;
            self.dismissed = false;
        }
    }

    fn matches(&self) -> Vec<&'static SlashCommand> {
        if self.dismissed {
            return vec![];
        }
        let mut entries: Vec<_> = self.query.as_deref().map_or_else(Vec::new, |query| {
            COMMANDS
                .iter()
                .filter(|entry| entry.name.starts_with(query))
                .collect()
        });
        entries.sort_unstable_by_key(|entry| entry.name);
        entries
    }

    pub fn area(&self, transcript: Rect) -> Rect {
        let count = self.matches().len();
        let height = if count == 0 {
            0
        } else {
            (count as u16 + 1).min(transcript.height)
        };
        Rect::new(
            transcript.x,
            transcript.bottom().saturating_sub(height),
            transcript.width,
            height,
        )
    }

    pub fn draw(&self, frame: &mut Frame, area: Rect) {
        if area.is_empty() {
            return;
        }
        frame.render_widget(Clear, area);
        frame.render_widget(Block::default().style(Theme::panel()), area);
        if area.height > 1 {
            let style = Style::default()
                .fg(Theme::panel()
                    .bg
                    .expect("input background must be resolved"))
                .bg(Theme::text()
                    .bg
                    .expect("surface background must be defined"));
            frame.render_widget(
                Paragraph::new("▄".repeat(usize::from(area.width))).style(style),
                Rect::new(area.x, area.y, area.width, 1),
            );
        }
        let entries = self.matches();
        let rows = usize::from(area.height.saturating_sub(1).max(1));
        let offset = self.selected.saturating_add(1).saturating_sub(rows);
        for (index, entry) in entries.iter().enumerate().skip(offset).take(rows) {
            let row = Rect::new(
                area.x,
                area.y + u16::from(area.height > 1) + (index - offset) as u16,
                area.width,
                1,
            );
            let selected = index == self.selected;
            let style = if selected {
                Style::default()
                    .bg(Color::Rgb(224, 224, 224))
                    .fg(Color::Rgb(32, 32, 32))
            } else {
                Theme::panel()
            };
            frame.render_widget(Block::default().style(style), row);
            let name_style = if selected {
                style.add_modifier(Modifier::BOLD)
            } else {
                style
            };
            let description_style = if selected { style } else { Theme::muted() };
            let content = row.inner(Margin::new(super::HORIZONTAL_PADDING, 0));
            // Keep the command readable in narrow windows; omit shortcuts if both cannot fit.
            let shortcut = entry.shortcut.filter(|shortcut| {
                usize::from(content.width) >= entry.name.len() + 2 + shortcut.len()
            });
            let shortcut_width = shortcut.map_or(0, |shortcut| shortcut.len() as u16);
            let text_width = content
                .width
                .saturating_sub(shortcut_width + u16::from(shortcut.is_some()) * 2);
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(format!("{:<10}", entry.name), name_style),
                    Span::styled(entry.description, description_style),
                ])),
                Rect::new(content.x, content.y, text_width, 1),
            );
            if let Some(shortcut) = shortcut {
                frame.render_widget(
                    Paragraph::new(shortcut)
                        .style(description_style)
                        .alignment(Alignment::Right),
                    Rect::new(
                        content.right() - shortcut_width,
                        content.y,
                        shortcut_width,
                        1,
                    ),
                );
            }
        }
    }
}

pub(super) fn sync(app: &mut App) {
    app.slash.sync(&app.editor);
}

pub(super) fn visible(app: &App) -> bool {
    matches!(app.screen, Screen::Conversation)
        && app.state.permission_request.is_none()
        && !app.input_pending()
}

pub(super) fn popup(app: &App) -> Rect {
    if visible(app) {
        app.slash.area(app.message_area)
    } else {
        Rect::default()
    }
}

/// Returns true when the menu consumes the key. Enter still uses the normal submission path.
pub(super) fn handle(app: &mut App, key: KeyEvent) -> bool {
    sync(app);
    if !visible(app) || !key.modifiers.is_empty() {
        return false;
    }
    let entries = app.slash.matches();
    if entries.is_empty() {
        return false;
    }
    match key.code {
        KeyCode::Up => {
            app.slash.selected = (app.slash.selected + entries.len() - 1) % entries.len();
        }
        KeyCode::Down => {
            app.slash.selected = (app.slash.selected + 1) % entries.len();
        }
        KeyCode::Esc => app.slash.dismissed = true,
        KeyCode::Tab | KeyCode::Enter => {
            let name = entries[app.slash.selected].name;
            // Keep exact commands intact (including their editor undo history).
            if app.editor.lines()[0] != name {
                app.editor = editor();
                app.editor.insert_str(name);
                app.input_history.reset();
            }
            sync(app);
            app.slash.dismissed = true;
            return key.code == KeyCode::Tab;
        }
        _ => return false,
    }
    true
}
