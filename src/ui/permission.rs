use super::{
    App, Command, HORIZONTAL_PADDING, input, markdown,
    theme::{Role, Theme},
};
use crate::protocol::{PermissionDecision, PermissionRequest, PermissionScope};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Margin, Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Clear, Paragraph, Wrap},
};
use ratatui_textarea::TextArea;
use tokio::sync::mpsc;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum Choice {
    #[default]
    Yes,
    Session,
    No,
    Reason,
}

const CHOICES: [Choice; 4] = [Choice::Yes, Choice::Session, Choice::No, Choice::Reason];

impl Choice {
    fn letter(self) -> char {
        match self {
            Self::Yes => 'y',
            Self::Session => 's',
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
        Choice::Session => submit(app, PermissionDecision::AllowSession, None, commands),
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

fn details(request: &PermissionRequest) -> Text<'static> {
    let prefix = format!("{}: ", request.tool);
    let rules = request
        .rules
        .iter()
        .map(|rule| rule.strip_prefix(&prefix).unwrap_or(rule))
        .collect::<Vec<_>>()
        .join("; ");
    let mut lines = vec![Line::from(markdown::sanitize(&format!(
        "tool         : {}",
        request.tool
    )))];
    if let Some(agent) = &request.agent_id {
        lines.push(Line::from(markdown::sanitize(&format!(
            "subagent     : {agent}"
        ))));
    }
    if let Some(surface) = &request.surface
        && surface != &request.tool
    {
        lines.push(Line::from(markdown::sanitize(&format!(
            "surface      : {surface}"
        ))));
    }
    lines.push(Line::from(vec![
        Span::raw("rule         : "),
        Span::styled(
            markdown::sanitize(&rules),
            Theme::on(Role::Warning, Role::Input),
        ),
    ]));
    if request.tool == "bash" || request.tool == "pwsh" {
        let parsed = serde_json::from_str::<serde_json::Value>(&request.input).ok();
        let original = parsed
            .as_ref()
            .and_then(|input| input.get("command"))
            .and_then(|value| value.as_str())
            .unwrap_or(&request.input);
        let command = request.command.as_deref().unwrap_or(original);
        let full = request.full_command.as_deref().unwrap_or(original);
        let ranges = rule_ranges(request, command);
        lines.extend(command_lines("command      : ", command, &ranges));
        let offsets = if request.tool == "bash" {
            command_occurrences(full, command)
        } else {
            plain_command_occurrences(full, command)
        };
        let full_ranges = offsets
            .into_iter()
            .flat_map(|offset| {
                ranges
                    .iter()
                    .map(move |range| offset + range.start..offset + range.end)
            })
            .collect::<Vec<_>>();
        lines.extend(command_lines("full command : ", full, &full_ranges));
    } else {
        lines.extend(
            Text::from(markdown::sanitize(&format!(
                "input        : {}",
                request.input
            )))
            .lines,
        );
    }
    Text::from(lines)
}

/// Highlight literal captures only, not arguments covered by a wildcard.
/// Broad and uncertainty rules have no precise literal: mark the whole command.
fn rule_ranges(request: &PermissionRequest, command: &str) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    for rule in &request.rules {
        if rule == "*" || rule == &request.tool || request.session_scope == PermissionScope::Request
        {
            return std::iter::once(0..command.len()).collect();
        }
        let prefix = format!("{}: ", request.tool);
        let Some(pattern) = rule.strip_prefix(&prefix) else {
            continue;
        };
        let pattern = pattern
            .strip_suffix(" *")
            .filter(|prefix| *prefix == command)
            .unwrap_or(pattern);
        let mut expression = String::from("(?s)^");
        let mut literal = String::new();
        for ch in pattern.chars() {
            if matches!(ch, '*' | '?') {
                if !literal.is_empty() {
                    expression.push_str(&format!("({})", regex::escape(&literal)));
                    literal.clear();
                }
                expression.push_str(if ch == '*' { ".*" } else { "." });
            } else {
                literal.push(ch);
            }
        }
        if !literal.is_empty() {
            expression.push_str(&format!("({})", regex::escape(&literal)));
        }
        expression.push('$');
        if let Ok(regex) = regex::Regex::new(&expression)
            && let Some(captures) = regex.captures(command)
        {
            if captures.len() == 1 {
                return std::iter::once(0..command.len()).collect();
            }
            ranges.extend(captures.iter().skip(1).flatten().filter_map(|capture| {
                let text = capture.as_str();
                let start = capture.start() + text.len() - text.trim_start().len();
                let end = capture.start() + text.trim_end().len();
                (start < end).then_some(start..end)
            }));
        }
    }
    ranges
}

/// Use shell node boundaries so quoted text resembling a command is not marked.
fn command_occurrences(full: &str, command: &str) -> Vec<usize> {
    if full == command {
        return vec![0];
    }
    let mut parser = tree_sitter::Parser::new();
    if parser
        .set_language(&tree_sitter_bash::LANGUAGE.into())
        .is_err()
    {
        return Vec::new();
    }
    let Some(tree) = parser.parse(full, None) else {
        return Vec::new();
    };
    let mut offsets = Vec::new();
    let mut nodes = vec![tree.root_node()];
    while let Some(node) = nodes.pop() {
        if node.kind() == "command" && node.utf8_text(full.as_bytes()).ok() == Some(command) {
            offsets.push(node.start_byte());
        }
        let mut cursor = node.walk();
        nodes.extend(node.named_children(&mut cursor));
    }
    offsets
}

/// Conservative plain command offset finder without tree-sitter AST parsing.
fn plain_command_occurrences(full: &str, command: &str) -> Vec<usize> {
    if full == command {
        return vec![0];
    }
    full.match_indices(command)
        .map(|(offset, _)| offset)
        .collect()
}

fn command_lines(
    label: &str,
    command: &str,
    ranges: &[std::ops::Range<usize>],
) -> Vec<Line<'static>> {
    // Sanitize the whole source before tokenization so escape sequences cannot
    // be split across syntax spans. Remap source ranges for removed controls/tabs.
    let ranges = ranges
        .iter()
        .map(|range| {
            markdown::sanitize(&command[..range.start]).len()
                ..markdown::sanitize(&command[..range.end]).len()
        })
        .collect::<Vec<_>>();
    let mut offset = 0;
    let mut lines = markdown::shell(&markdown::sanitize(command));
    for line in &mut lines {
        let mut spans = Vec::new();
        for span in &line.spans {
            let start = offset;
            let end = start + span.content.len();
            let mut boundaries = vec![start, end];
            for range in &ranges {
                if range.start < end && range.end > start {
                    boundaries.extend([range.start.max(start), range.end.min(end)]);
                }
            }
            boundaries.sort_unstable();
            boundaries.dedup();
            for pair in boundaries.windows(2) {
                let style = if ranges.iter().any(|range| range.contains(&pair[0])) {
                    span.style.patch(Theme::on(Role::Warning, Role::Input))
                } else {
                    span.style
                };
                spans.push(Span::styled(
                    span.content[pair[0] - start..pair[1] - start].to_owned(),
                    style,
                ));
            }
            offset = end;
        }
        // shell() omits each newline from its line spans.
        offset += 1;
        line.spans = spans;
    }
    if let Some(first) = lines.first_mut() {
        first.spans.insert(0, Span::raw(label.to_owned()));
    }
    lines
}

fn session_label(request: &PermissionRequest) -> String {
    if request.session_scope == PermissionScope::Request {
        return "Yes, allow identical request for this session".into();
    }
    if request.rules.len() != 1 {
        return "Yes, allow these rules for this session".into();
    }
    let rule = &request.rules[0];
    let prefix = format!("{}: ", request.tool);
    let pattern = if rule == "*" || rule == &request.tool {
        "*"
    } else if let Some(pattern) = rule.strip_prefix(&prefix) {
        pattern
    } else {
        return format!("Yes, allow {rule:?} for this session");
    };
    format!("Yes, allow {} {pattern:?} for this session", request.tool)
}

/// Matches the selected slash menu row: a bright band with dark text.
fn selected_style() -> Style {
    Theme::selected()
}

fn options(app: &App, request: &PermissionRequest) -> Text<'static> {
    let labels = [
        "Yes".to_owned(),
        session_label(request),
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
        "Enter a reason (1–4000 characters) · esc back".into()
    } else if app.permission.reason.is_some() {
        "enter deny with reason · shift+enter newline · esc back".into()
    } else if let Some(choice) = app.permission.armed {
        format!(
            "Press {} again or enter to confirm · esc deny",
            choice.letter()
        )
    } else {
        "↑/↓ move · enter confirm · esc deny · press a letter, then again to confirm\nPgUp/PgDn or mouse wheel: view details · Ctrl+C: cancel".into()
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
        let details = Paragraph::new(details(request)).wrap(Wrap { trim: false });
        let options = options(app, request);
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
