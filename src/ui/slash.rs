use super::{App, Screen, candidate_menu::CandidateMenu, input::draft as editor};
use crate::protocol::PromptCommand;
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    Frame,
    layout::{Alignment, Rect},
    text::{Line, Span},
    widgets::Paragraph,
};
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Worktree,
    New,
    Compact,
    Copy,
    FullAccess,
    Reload,
    Rewind,
    Mcp,
    Queued,
    Resume,
    Help,
}

pub(super) struct SlashCommand {
    pub name: &'static str,
    description: &'static str,
    shortcut: Option<&'static str>,
    action: Action,
}

/// One candidate menu row: a built-in command or a prompt template.
#[derive(Clone)]
struct Entry {
    name: String,
    description: String,
    hint: Option<String>,
    shortcut: Option<&'static str>,
}

pub(super) const COMMANDS: &[SlashCommand] = &[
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
        name: "/copy",
        description: "Copy the last completed agent reply",
        shortcut: None,
        action: Action::Copy,
    },
    SlashCommand {
        name: "/full-access",
        description: "Toggle unrestricted file access for this session",
        shortcut: Some("Ctrl+Y"),
        action: Action::FullAccess,
    },
    SlashCommand {
        name: "/reload",
        description: "Reload configuration and instructions",
        shortcut: None,
        action: Action::Reload,
    },
    SlashCommand {
        name: "/rewind",
        description: "Rewind to an earlier message",
        shortcut: Some("Esc Esc"),
        action: Action::Rewind,
    },
    SlashCommand {
        name: "/mcp",
        description: "Open MCP servers",
        shortcut: Some("Ctrl+`"),
        action: Action::Mcp,
    },
    SlashCommand {
        name: "/queued",
        description: "Show queued messages",
        shortcut: None,
        action: Action::Queued,
    },
    SlashCommand {
        name: "/resume",
        description: "Resume a saved session",
        shortcut: Some("Ctrl+R"),
        action: Action::Resume,
    },
];

/// The built-in action a submitted line starts with. The line may continue
/// with more input; that trailing text is ignored so `/compact now` still
/// compacts. The name must end at a word boundary so longer names (`/helper`,
/// `/compactor`) and prompt templates keep their arguments and go to the core.
pub(super) fn action(text: &str) -> Option<Action> {
    COMMANDS.iter().find_map(|entry| {
        let rest = text.strip_prefix(entry.name)?;
        (rest.is_empty() || rest.starts_with(char::is_whitespace)).then_some(entry.action)
    })
}

/// Ranks how `name` matches `needle` (without leading `/`):
/// 0 = full command prefix, 1 = local name prefix after `:`, 2 = `-`/`_` word prefix.
fn match_rank(name: &str, needle: &str) -> Option<u8> {
    let cmd = name.strip_prefix('/').unwrap_or(name);
    if needle.is_empty() || cmd.starts_with(needle) {
        return Some(0);
    }
    let local = cmd.split_once(':').map(|(_, tail)| tail);
    if local.is_some_and(|tail| tail.starts_with(needle)) {
        return Some(1);
    }
    let target = local.unwrap_or(cmd);
    target
        .match_indices(['-', '_'])
        .any(|(idx, sep)| target[idx + sep.len()..].starts_with(needle))
        .then_some(2)
}

/// Commands the menu must never send on their own: selecting one only completes
/// the name, because the user still has to type the required trailing input.
fn needs_input(name: &str) -> bool {
    COMMANDS
        .iter()
        .any(|entry| entry.name == name && entry.action == Action::Worktree)
}

#[derive(Default)]
pub(super) struct Menu {
    query: Option<String>,
    selected: usize,
    /// Index of the first entry the viewport shows. Paging moves the viewport
    /// itself, so the selection can leave its row; arrows pull it back with
    /// minimum movement.
    scroll: usize,
    /// Entry rows the viewport last showed; the PageUp/PageDown step.
    rows: usize,
    dismissed: bool,
    prompts: Vec<PromptCommand>,
    skills: Vec<PromptCommand>,
    marquee: Option<Marquee>,
}

struct Marquee {
    name: String,
    text: String,
    width: usize,
    started_at: Instant,
}

impl Menu {
    pub fn sync(
        &mut self,
        editor: &ratatui_textarea::TextArea<'_>,
        prompts: &[PromptCommand],
        skills: &[PromptCommand],
    ) {
        if self.prompts != prompts || self.skills != skills {
            self.prompts = prompts.to_vec();
            self.skills = skills.to_vec();
            self.marquee = None;
            self.selected = 0;
            self.scroll = 0;
            self.dismissed = false;
        }
        let query = editor.lines().first().filter(|text| {
            editor.lines().len() == 1
                && text.starts_with('/')
                && !text.chars().any(char::is_whitespace)
                && editor.cursor() == (0, text.chars().count())
        });
        if query.map(String::as_str) != self.query.as_deref() {
            self.query = query.cloned();
            self.marquee = None;
            self.selected = 0;
            self.scroll = 0;
            self.dismissed = false;
        }
    }

    fn matches(&self) -> Vec<Entry> {
        if self.dismissed {
            return vec![];
        }
        let Some(query) = self.query.as_deref() else {
            return vec![];
        };
        let needle = query.strip_prefix('/').unwrap_or(query);
        let mut matched: Vec<(u8, Entry)> = self
            .rows()
            .into_iter()
            .filter_map(|entry| match_rank(&entry.name, needle).map(|rank| (rank, entry)))
            .collect();
        matched.sort_by_key(|(rank, _)| *rank);
        matched.into_iter().map(|(_, entry)| entry).collect()
    }

    /// Every command the menu can show. The name column derives from this full
    /// catalog, so rows keep their alignment while the query filters them.
    fn rows(&self) -> Vec<Entry> {
        let mut entries: Vec<Entry> = COMMANDS
            .iter()
            .map(|entry| Entry {
                name: entry.name.into(),
                description: entry.description.into(),
                hint: None,
                shortcut: entry.shortcut,
            })
            .chain(self.prompts.iter().map(|prompt| Entry {
                name: prompt.name.clone(),
                description: prompt.description.clone(),
                hint: prompt.argument_hint.clone(),
                shortcut: None,
            }))
            .chain(self.skills.iter().map(|skill| Entry {
                name: skill.name.clone(),
                description: skill.description.clone(),
                hint: skill.argument_hint.clone(),
                shortcut: None,
            }))
            .collect();
        entries.sort_unstable_by(|left, right| left.name.cmp(&right.name));
        entries
    }

    /// Width of the shared name column: the longest command name plus a gap,
    /// so descriptions line up even when template names are long. The column
    /// stays between [`MIN_NAME_WIDTH`] and half the terminal; longer names
    /// truncate with an ellipsis so descriptions keep the rest of the row.
    pub(super) fn name_width(&self, terminal: u16) -> usize {
        let desired = self
            .rows()
            .iter()
            .map(|entry| entry.name.width())
            .max()
            .unwrap_or(0)
            .saturating_add(2);
        let cap = (usize::from(terminal) / 2).max(MIN_NAME_WIDTH);
        desired.clamp(MIN_NAME_WIDTH, cap)
    }

    /// Bottom-anchored inside the region: the popup ends at the input panel and
    /// overlays the working band as its own layer instead of stacking above it.
    pub fn area(&self, region: Rect) -> Rect {
        let count = self.matches().len();
        let height = CandidateMenu::height(count).min(region.height);
        Rect::new(
            region.x,
            region.bottom().saturating_sub(height),
            region.width,
            height,
        )
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect) {
        self.draw_at(frame, area, Instant::now());
    }

    pub(super) fn draw_at(&mut self, frame: &mut Frame, area: Rect, now: Instant) {
        if area.is_empty() {
            self.marquee = None;
            return;
        }
        let menu = CandidateMenu::draw(frame, area);
        let entries = self.matches();
        let name_width = self.name_width(area.width);
        let mut animating = false;
        let rows = usize::from(menu.rows.height);
        self.rows = rows;
        self.scroll = super::paging::follow(self.selected, self.scroll, rows, entries.len());
        let offset = self.scroll;
        for (index, entry) in entries.iter().enumerate().skip(offset).take(rows) {
            let selected = index == self.selected;
            let Some(row) = menu.row(frame, index - offset, selected) else {
                continue;
            };
            let name_style = row.primary;
            let description_style = row.secondary;
            let content = row.content;
            // Built-in keyboard shortcuts keep their right-aligned slot. Template
            // hints and descriptions instead share one continuous text viewport.
            let trailing = entry
                .shortcut
                .filter(|label| usize::from(content.width) >= name_width + 2 + label.width());
            let trailing_width = trailing.map_or(0, |label| label.width() as u16);
            // Templates use all remaining space after the command name.
            let text_width = content
                .width
                .saturating_sub(trailing_width + u16::from(trailing.is_some()) * 2);
            let detail = match entry.hint.as_deref().filter(|hint| !hint.is_empty()) {
                Some(hint) if !entry.description.is_empty() => {
                    format!("{hint} {}", entry.description)
                }
                Some(hint) => hint.to_owned(),
                None => entry.description.clone(),
            };
            let width = usize::from(text_width).saturating_sub(name_width);
            let elapsed = if selected && width > 3 && detail.width() > width {
                animating = true;
                let restart = self.marquee.as_ref().is_none_or(|marquee| {
                    marquee.name != entry.name || marquee.text != detail || marquee.width != width
                });
                if restart {
                    self.marquee = Some(Marquee {
                        name: entry.name.clone(),
                        text: detail.clone(),
                        width,
                        started_at: now,
                    });
                }
                Some(now.saturating_duration_since(self.marquee.as_ref().unwrap().started_at))
            } else {
                None
            };
            let shown = fit_detail(&detail, width, elapsed);
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(pad_name(&entry.name, name_width), name_style),
                    Span::styled(shown, description_style),
                ])),
                Rect::new(content.x, content.y, text_width, 1),
            );
            if let Some(label) = trailing {
                frame.render_widget(
                    Paragraph::new(label)
                        .style(description_style)
                        .alignment(Alignment::Right),
                    Rect::new(
                        content.right() - trailing_width,
                        content.y,
                        trailing_width,
                        1,
                    ),
                );
            }
        }
        if !animating {
            self.marquee = None;
        }
    }
}

// A readable ~5.6 terminal cells/second, with a one-second pause at both ends.
// The terminal's existing 50 ms redraw tick drives this; no extra task is needed.
const MARQUEE_STEP: Duration = Duration::from_millis(180);
const MARQUEE_PAUSE: Duration = Duration::from_secs(1);

fn marquee_offset(max: usize, elapsed: Duration) -> usize {
    let pause = MARQUEE_PAUSE.as_millis();
    let travel = max as u128 * MARQUEE_STEP.as_millis();
    let phase = elapsed.as_millis() % (2 * (pause + travel));
    if phase < pause {
        0
    } else if phase < pause + travel {
        ((phase - pause) / MARQUEE_STEP.as_millis()) as usize
    } else if phase < 2 * pause + travel {
        max
    } else {
        max - ((phase - 2 * pause - travel) / MARQUEE_STEP.as_millis()) as usize
    }
}

/// A display-cell viewport, keeping grapheme clusters intact even at wide-character edges.
fn text_window(text: &str, offset: usize, width: usize) -> String {
    let mut shown = String::new();
    let mut position = 0;
    let end = offset.saturating_add(width);
    for grapheme in text.graphemes(true) {
        let next = position + grapheme.width();
        if position >= end {
            break;
        }
        if position >= offset && next <= end {
            shown.push_str(grapheme);
        } else if next > offset {
            // A clipped wide glyph occupies blank cells, not half a glyph.
            let blanks = next.min(end).saturating_sub(position.max(offset));
            shown.push_str(&" ".repeat(blanks));
        }
        position = next;
    }
    shown
}

pub(super) fn fit_detail(text: &str, width: usize, elapsed: Option<Duration>) -> String {
    let full_width = text.width();
    if full_width <= width {
        return text.to_owned();
    }
    if width <= 3 {
        return ".".repeat(width);
    }
    let max = full_width - (width - 3);
    let offset = elapsed.map_or(0, |elapsed| marquee_offset(max, elapsed));
    // Narrow viewports have room for only one omission marker and some text.
    let prefix = if offset > 0 && (width > 6 || offset == max) {
        "..."
    } else {
        ""
    };
    let available = width - prefix.len();
    let suffix = if full_width - offset > available {
        "..."
    } else {
        ""
    };
    let window = text_window(text, offset, available - suffix.len());
    format!("{prefix}{window}{suffix}")
}

/// The name column never shrinks below this, even in tiny terminals.
const MIN_NAME_WIDTH: usize = 5;

/// Renders a command name inside the name column, truncating with an ellipsis.
pub(super) fn fit_name(name: &str, column: usize) -> String {
    if name.width() <= column {
        return name.to_owned();
    }
    let budget = column.saturating_sub(1);
    let mut shown = String::new();
    let mut width = 0;
    for c in name.chars() {
        let next = c.width().unwrap_or(0);
        if width + next > budget {
            break;
        }
        shown.push(c);
        width += next;
    }
    shown.push('…');
    shown
}

/// Pads a command name to the shared name column by display width.
fn pad_name(name: &str, column: usize) -> String {
    let mut padded = fit_name(name, column);
    padded.push_str(&" ".repeat(column.saturating_sub(padded.width())));
    padded
}

pub(super) fn sync(app: &mut App) {
    app.slash
        .sync(&app.editor, &app.state.prompts, &app.state.skills);
}

pub(super) fn visible(app: &App) -> bool {
    matches!(app.screen, Screen::Conversation)
        && app.state.permission_request.is_none()
        && !app.input_pending()
        && app.rewind.is_none()
}

pub(super) fn popup(app: &App) -> Rect {
    if visible(app) {
        app.slash.area(app.menu_region)
    } else {
        Rect::default()
    }
}

/// Returns true when the menu consumes the key. Enter falls through to the
/// normal submission path, except when it only completes a command that still
/// needs trailing input.
pub(super) fn handle(app: &mut App, key: KeyEvent) -> bool {
    sync(app);
    if !visible(app) || !key.modifiers.is_empty() {
        return false;
    }
    let entries = app.slash.matches();
    if entries.is_empty() {
        return false;
    }
    // Reloads can shrink the list while the menu is open.
    app.slash.selected = app.slash.selected.min(entries.len() - 1);
    match key.code {
        KeyCode::Up => {
            app.slash.selected = (app.slash.selected + entries.len() - 1) % entries.len();
            app.slash.marquee = None;
        }
        KeyCode::Down => {
            app.slash.selected = (app.slash.selected + 1) % entries.len();
            app.slash.marquee = None;
        }
        // Like the session list, and never the message viewport behind the menu.
        KeyCode::PageUp | KeyCode::PageDown => {
            let (selected, scroll) = super::paging::page(
                app.slash.selected,
                app.slash.scroll,
                app.slash.rows,
                entries.len(),
                key.code == KeyCode::PageDown,
            );
            app.slash.selected = selected;
            app.slash.scroll = scroll;
            app.slash.marquee = None;
        }
        KeyCode::Esc => app.slash.dismissed = true,
        KeyCode::Tab | KeyCode::Enter => {
            let name = entries[app.slash.selected].name.clone();
            // Keep exact commands intact (including their editor undo history).
            let typed = app.editor.lines()[0] == name;
            if !typed {
                app.editor = editor();
                app.editor.insert_str(&name);
                app.input_history.reset();
            }
            sync(app);
            app.slash.dismissed = true;
            // Selecting a command that needs trailing input only completes its
            // name like Tab; sending it empty is meaningless. A fully typed line
            // still submits through the normal path.
            return key.code == KeyCode::Tab || (!typed && needs_input(&name));
        }
        _ => return false,
    }
    true
}
