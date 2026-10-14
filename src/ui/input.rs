use super::{
    App, HORIZONTAL_PADDING, display, markdown,
    theme::{Role, Theme},
};
use crate::protocol::ItemKind;
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Margin, Position, Rect},
    style::Modifier,
    text::{Line, Span},
    widgets::{Block, Padding, Paragraph},
};
use ratatui_textarea::{TextArea, WrapMode};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub(super) struct InputLayout {
    pub transcript: Rect,
    /// Band above the transcript reserved for the wordmark, empty when it stays hidden.
    pub(super) header: Rect,
    pub(super) panel: Rect,
    editor: Rect,
    status: Rect,
    edge: Rect,
    pub(super) directory: Rect,
    content_rows: usize,
}

impl InputLayout {
    /// `welcome` reserves the top rows of a new conversation for the Sparrow wordmark.
    pub fn new(area: Rect, rows: usize, welcome: bool) -> Self {
        let padding = u16::from(area.height >= 6);
        let input_height = editor_height(area.height, rows).saturating_add(1 + padding * 3);
        let top_height = area.height.saturating_sub(input_height.saturating_add(1));
        let panel = Rect::new(
            area.x,
            area.y.saturating_add(top_height),
            area.width,
            area.height.saturating_sub(top_height.saturating_add(1)),
        );
        let parts = Layout::vertical([
            Constraint::Length(padding),
            Constraint::Min(1),
            Constraint::Length(padding),
            Constraint::Length(1),
            Constraint::Length(padding),
        ])
        .split(panel);
        let header_height = super::logo::height(welcome, area.width, top_height);
        Self {
            transcript: Rect::new(
                area.x,
                area.y.saturating_add(header_height),
                area.width,
                top_height.saturating_sub(header_height),
            ),
            header: Rect::new(area.x, area.y, area.width, header_height),
            panel,
            editor: parts[1],
            status: parts[3].inner(Margin::new(HORIZONTAL_PADDING, 0)),
            edge: parts[4],
            directory: Rect::new(
                area.x.saturating_add(area.width.min(1)),
                area.bottom().saturating_sub(1),
                area.width.saturating_sub(1),
                area.height.min(1),
            ),
            content_rows: rows,
        }
    }

    pub fn selectable(&self) -> Vec<Rect> {
        vec![
            // The message blocks keep a two-column padding on both sides: like the
            // editor's own margin, it is not text a selection may reach.
            self.transcript.inner(Margin::new(HORIZONTAL_PADDING, 0)),
            self.editor.inner(Margin::new(HORIZONTAL_PADDING, 0)),
            self.status,
            self.directory,
        ]
    }

    pub fn draw(&self, frame: &mut Frame, app: &mut App) -> Option<Position> {
        frame.render_widget(Block::default().style(Theme::panel()), self.panel);
        let cursor = if app.is_shell_view() {
            frame.render_widget(
                Paragraph::new("Shell output (read-only) · Esc: main conversation")
                    .style(Theme::muted()),
                self.editor.inner(Margin::new(HORIZONTAL_PADDING, 0)),
            );
            None
        } else {
            let editor = app.editor.area_mut();
            configure_editor(editor);
            draw_editor(frame, editor, self.editor, self.content_rows);
            cursor_position(frame, self.editor)
        };
        draw_edge(frame, self.edge, "▀");
        draw_status(frame, app, self.status);
        self.draw_directory(frame, app);
        cursor
    }

    pub(super) fn draw_directory(&self, frame: &mut Frame, app: &mut App) {
        let path = markdown::sanitize(&display::home_path(
            &app.state.cwd,
            dirs::home_dir().as_deref(),
        ));
        let branch = app
            .git_branch
            .as_deref()
            .map(|branch| format!(" ({})", markdown::sanitize(branch)))
            .unwrap_or_default();
        // Reserve the branch label, then let the path window use every remaining column.
        let width = usize::from(self.directory.width)
            .saturating_sub(UnicodeWidthStr::width(branch.as_str()));
        app.path_limit = display::path_limit(&path, width);
        app.path_scroll = app.path_scroll.min(app.path_limit);
        app.path_area = self.directory;
        let visible = display::path_window(&path, width, app.path_scroll);
        let label = format!("{visible}{branch}");
        // A click only copies from the columns the label covers; the blank tail of
        // the row is not text. Graphemes are measured like the renderer does.
        app.path_text_width = u16::try_from(display::text_width(&label))
            .unwrap_or(u16::MAX)
            .min(self.directory.width);
        frame.render_widget(
            Paragraph::new(label).style(Theme::style(Role::Path)),
            self.directory,
        );
    }
}

pub(super) fn draft() -> super::pastes::Draft {
    super::pastes::Draft::new(editor())
}

pub(super) fn editor() -> TextArea<'static> {
    let mut area = TextArea::default();
    area.set_wrap_mode(WrapMode::Glyph);
    configure_editor(&mut area);
    area
}

fn configure_editor(area: &mut TextArea<'_>) {
    area.set_style(Theme::panel());
    area.set_cursor_style(Theme::panel().add_modifier(Modifier::REVERSED));
    area.set_cursor_line_style(Theme::panel());
    area.set_placeholder_style(Theme::muted());
    // Replace the library's hardcoded light blue so the theme may configure the
    // selection band. The overlay keeps the inherited foreground transparent:
    // selected text keeps the editor's own color under the band.
    area.set_selection_style(Theme::overlay(Role::InputSelection));
    area.set_block(
        Block::default()
            .style(Theme::panel())
            .padding(Padding::horizontal(HORIZONTAL_PADDING)),
    );
}

pub(super) fn editor_rows(editor: &TextArea<'_>, width: u16) -> usize {
    let width = usize::from(width.saturating_sub(HORIZONTAL_PADDING * 2).max(1));
    // Match TextArea's Glyph wrapping, not Paragraph's word wrapping, which can discard
    // spaces. Count each grapheme intact and expand tabs from the start of its visual row.
    editor
        .lines()
        .iter()
        .map(|text| {
            let mut rows = 1;
            let mut column = 0;
            let mut has_grapheme = false;
            for grapheme in text.graphemes(true) {
                let mut next = editor_column(grapheme, column, editor.tab_length());
                if has_grapheme && next > width {
                    rows += 1;
                    next = editor_column(grapheme, 0, editor.tab_length());
                }
                column = next;
                has_grapheme = true;
            }
            rows
        })
        .sum()
}

fn editor_column(text: &str, start: usize, tab_length: u8) -> usize {
    use unicode_width::UnicodeWidthChar;

    // TextArea measures the characters within a grapheme separately, including emoji.
    text.chars().fold(start, |column, character| {
        if character == '\t' {
            let tab = usize::from(tab_length);
            column + if tab > 0 { tab - column % tab } else { 0 }
        } else {
            column + character.width().unwrap_or(0)
        }
    })
}

pub(super) fn editor_height(terminal_height: u16, rows: usize) -> u16 {
    rows.min(usize::from(terminal_height.saturating_sub(8).clamp(1, 12)))
        .max(1) as u16
}

/// Draw the editor and pull its viewport back when it stayed scrolled past the last row.
///
/// `TextArea` moves its viewport only to follow the cursor, so deleting lines or growing the
/// panel can leave the view scrolled past the end of the text, which draws blank rows below the
/// last line. The first pass gives the viewport top: the cursor is always kept in view, so its
/// drawn row is its screen row minus that top. The second pass redraws the editor with the
/// viewport pulled back when the top row sits past the last content row.
fn draw_editor(frame: &mut Frame, editor: &mut TextArea<'_>, area: Rect, rows: usize) {
    frame.render_widget(&*editor, area);
    let Some(mut overshoot) = scroll_overshoot(frame, editor, area, rows) else {
        return;
    };
    // Shifting the text up leaves the cells the first pass wrote below the new line ends, so
    // the second pass starts from a clean area. This also drops the old cursor highlight.
    clear_area(frame, area);
    while overshoot > 0 {
        let step = i16::try_from(overshoot).unwrap_or(i16::MAX);
        editor.scroll((-step, 0));
        overshoot -= usize::from(step.unsigned_abs());
    }
    frame.render_widget(&*editor, area);
}

fn clear_area(frame: &mut Frame, area: Rect) {
    let buffer = frame.buffer_mut();
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            buffer[(x, y)].reset();
        }
    }
}

/// Rows by which the editor viewport sits past the last content row.
///
/// The result is capped at how far the viewport can move up while keeping the cursor on the row
/// where it was drawn.
fn scroll_overshoot(
    frame: &mut Frame,
    editor: &TextArea<'_>,
    area: Rect,
    rows: usize,
) -> Option<usize> {
    let cursor = cursor_position(frame, area)?;
    let drawn = usize::from(cursor.y.saturating_sub(area.y));
    let top = editor.screen_cursor().row.saturating_sub(drawn);
    let last_top = rows.saturating_sub(usize::from(area.height));
    let limit = usize::from(area.height.saturating_sub(1)).saturating_sub(drawn);
    Some(top.saturating_sub(last_top).min(limit)).filter(|overshoot| *overshoot > 0)
}

/// Half-block row blending one panel edge into the surface beyond it. `▀` fills
/// the upper half with the panel background, as a panel closing downward does;
/// `▄` fills the lower half, as a panel opening upward does.
pub(super) fn draw_edge(frame: &mut Frame, area: Rect, symbol: &str) {
    let style = ratatui::style::Style::default()
        .fg(Theme::panel()
            .bg
            .expect("input background must be resolved"))
        .bg(Theme::text()
            .bg
            .expect("surface background must be defined"));
    frame.render_widget(
        Paragraph::new(symbol.repeat(usize::from(area.width))).style(style),
        area,
    );
}

fn context_label(app: &App) -> Line<'static> {
    let state = app.conversation_state();
    let sent = state.items.iter().any(|item| item.kind == ItemKind::User);
    let usage = if sent { state.context_tokens } else { Some(0) };
    let percentage = usage.map_or_else(
        || "?".into(),
        |tokens| {
            format!(
                "{:.1}",
                tokens as f64 / state.context_window.max(1) as f64 * 100.0
            )
        },
    );
    let cache = state
        .cache_hit_rate
        .filter(|rate| sent && rate.is_finite() && (0.0..=100.0).contains(rate))
        .map(|rate| format!(" ({rate:.1}%)"));
    let mut spans = vec![Span::styled(
        format!("{percentage}%/{}", token_count(state.context_window)),
        Theme::style(Role::Context),
    )];
    if let Some(cache) = cache {
        spans.push(Span::styled(cache, Theme::style(Role::ContextDetail)));
    }
    Line::from(spans)
}

fn draw_status(frame: &mut Frame, app: &App, area: Rect) {
    if app.rewind.is_some() {
        frame.render_widget(
            Paragraph::new("Up/Down: select  PgUp/PgDn: page  Esc: close  Enter: rewind")
                .style(Theme::muted()),
            area,
        );
        return;
    }
    if app.queue.expanded || app.queue.editing.is_some() {
        let hint = if app.queue.editing.is_some() {
            "Up/Down: select  Esc: cancel  Enter: save"
        } else {
            "Up/Down: select  Esc: close  Alt+Enter: steer  Enter: edit"
        };
        frame.render_widget(Paragraph::new(hint).style(Theme::muted()), area);
        return;
    }
    let state = app.conversation_state();
    let thinking = if state.thinking_level == "off" {
        String::new()
    } else {
        format!(" · {}", state.thinking_level)
    };
    let right = if app.viewed_task.is_some() {
        // A viewer is named by the task it shows, in the place the model and
        // thinking level take in the main conversation. Returning to the main
        // conversation is the menu's own Esc, so no hint belongs here.
        let name = markdown::sanitize(&state.session_title)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let width = usize::from(area.width).saturating_sub(context_label(app).width() + 1);
        display::list_row(&name, "", width as u16)
    } else {
        format!(
            "{}{}",
            markdown::sanitize(&state.model_name),
            markdown::sanitize(&thinking)
        )
    };
    frame.render_widget(
        Paragraph::new(context_label(app)).style(Theme::panel()),
        area,
    );
    // No paragraph style here: it would repaint the whole row and erase the left label's
    // foreground. The enclosing panel block already paints the row background.
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(right, Theme::style(Role::Model))))
            .alignment(Alignment::Right),
        area,
    );
}

pub(super) fn cursor_position(frame: &mut Frame, area: Rect) -> Option<Position> {
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            if frame.buffer_mut()[(x, y)]
                .modifier
                .contains(Modifier::REVERSED)
            {
                return Some(Position::new(x, y));
            }
        }
    }
    None
}

fn token_count(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1000 {
        format!("{:.0}K", tokens as f64 / 1000.0)
    } else {
        tokens.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{buffer::Buffer, style::Color, widgets::Widget};
    use ratatui_textarea::CursorMove;

    #[test]
    fn row_count_matches_glyph_wrapping_for_unicode_spaces_tabs_and_empty_lines() {
        for text in [
            "",
            "\n\n",
            "abc\n\n",
            "为配置文件增加模型默认 thinking level 的选项（~/.config/sparrow/config.json）",
            "a b  c   d    e     ",
            "a\tb\t中\tc\t",
            "中文ＡＢ（mixed）中文",
            "e\u{301}e\u{301} 中 👩‍💻 🇨🇳 👍🏽",
            "\u{301}a\u{301}中",
        ] {
            for width in 5..=84 {
                for tab_length in [0, 2, 4, 8] {
                    let mut editor = editor();
                    editor.set_tab_length(tab_length);
                    editor.insert_str(text);
                    editor.move_cursor(CursorMove::Bottom);
                    editor.move_cursor(CursorMove::End);
                    let area = Rect::new(0, 0, width, 24);
                    let mut buffer = Buffer::empty(area);
                    (&editor).render(area, &mut buffer);
                    assert_eq!(
                        editor_rows(&editor, width),
                        editor.screen_cursor().row + 1,
                        "text={text:?}, width={width}, tab_length={tab_length}",
                    );
                }
            }
        }
    }

    #[test]
    fn selection_style_binds_the_input_selection_role_and_keeps_selected_text_colors() {
        let selection = Theme::overlay(Role::InputSelection);
        // The inherited foreground stays transparent while the explicit
        // background paints the band, matching the widget's old light blue.
        assert_eq!(selection.fg, None);
        assert_eq!(selection.bg, Some(Color::Indexed(12)));
        let mut editor = editor();
        assert_eq!(editor.selection_style(), selection);

        editor.insert_str("draft");
        editor.select_all();
        let area = Rect::new(0, 0, 20, 3);
        let mut buffer = Buffer::empty(area);
        (&editor).render(area, &mut buffer);
        for (offset, ch) in "draft".chars().enumerate() {
            let cell = &buffer[(HORIZONTAL_PADDING + offset as u16, 0)];
            assert_eq!(cell.symbol(), ch.to_string());
            // Selected text keeps the panel's own foreground under the band.
            assert_eq!(cell.fg, Theme::panel().fg.unwrap());
            assert_eq!(cell.bg, selection.bg.unwrap());
        }
        // Outside the selection the editor keeps the panel's own surface.
        assert_eq!(
            buffer[(HORIZONTAL_PADDING + 10, 0)].bg,
            Theme::panel().bg.unwrap()
        );
    }
}
