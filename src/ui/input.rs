use super::{
    App, HORIZONTAL_PADDING, display, markdown,
    theme::{Role, Theme},
};
use crate::protocol::ItemKind;
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Margin, Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Padding, Paragraph},
};
use ratatui_textarea::{TextArea, WrapMode};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Column kept between the directory row's content and the screen edge.
const DIRECTORY_MARGIN: u16 = 1;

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
        let top_bounds = Rect::new(area.x, area.y, area.width, top_height);
        let header = super::logo::area(welcome, top_bounds);
        Self {
            transcript: top_bounds,
            header,
            panel,
            editor: parts[1],
            status: parts[3].inner(Margin::new(HORIZONTAL_PADDING, 0)),
            edge: parts[4],
            directory: Rect::new(
                area.x.saturating_add(area.width.min(DIRECTORY_MARGIN)),
                area.bottom().saturating_sub(1),
                area.width.saturating_sub(DIRECTORY_MARGIN),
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

    /// First row of the draft, below the panel's top padding. A menu that starts
    /// at or above it covers every draft row instead of leaving one visible.
    pub(super) fn editor_top(&self) -> u16 {
        self.editor.y
    }

    pub fn draw(&self, frame: &mut Frame, app: &mut App) -> Option<Position> {
        frame.render_widget(Block::default().style(Theme::panel()), self.panel);
        let editor = app.editor.area_mut();
        configure_editor(editor);
        draw_editor(frame, editor, self.editor, self.content_rows);
        let cursor = cursor_position(editor, self.editor);
        if let Some(position) = cursor {
            draw_caret(frame, position);
        }
        draw_edge(frame, self.edge, "▀");
        draw_status(frame, app, self.status);
        self.draw_directory(frame, app);
        cursor
    }

    pub(super) fn draw_directory(&self, frame: &mut Frame, app: &mut App) {
        app.path_area = self.directory;
        app.branch_area = Rect::default();
        if draw_exit_hint(frame, app) {
            return;
        }
        let path = markdown::sanitize(&display::home_path(
            &app.state.cwd,
            crate::paths::home().ok().as_deref(),
        ));
        let branch = app
            .git_branch
            .as_deref()
            .map(|branch| format!(" ({})", markdown::sanitize(branch)))
            .unwrap_or_default();
        // Full Access is pinned to the right margin. Reserve it before sizing the path
        // window so the path and the warning stay separated by at least two columns.
        let warning = app.state.full_access.then_some("Full Access");
        let total = usize::from(self.directory.width);
        let margin = usize::from(DIRECTORY_MARGIN);
        let warning_width = warning
            .map(display::text_width)
            .unwrap_or(0)
            .min(total.saturating_sub(margin));
        let warning_start = total.saturating_sub(warning_width + margin);
        let left_width = match warning {
            Some(_) => warning_start.saturating_sub(2),
            None => total,
        };
        // Reserve the branch label, then let the path window use every remaining column.
        let width = left_width.saturating_sub(UnicodeWidthStr::width(branch.as_str()));
        app.path_limit = display::path_limit(&path, width);
        app.path_scroll = app.path_scroll.min(app.path_limit);
        let visible = display::path_window(&path, width, app.path_scroll);
        // With the warning present the left label must not run underneath it.
        let branch = if warning.is_some() {
            clip(
                &branch,
                left_width.saturating_sub(display::text_width(&visible)),
            )
        } else {
            branch
        };
        if !branch.is_empty() {
            // The separating space is not part of the branch target. Clip the
            // decorated label to the row, including wide Unicode cell widths.
            let offset = display::text_width(&visible).saturating_add(1);
            let offset = u16::try_from(offset)
                .unwrap_or(u16::MAX)
                .min(self.directory.width);
            let available = if warning.is_some() {
                left_width.saturating_sub(usize::from(offset))
            } else {
                usize::from(self.directory.width.saturating_sub(offset))
            };
            app.branch_area = Rect::new(
                self.directory.x.saturating_add(offset),
                self.directory.y,
                u16::try_from(available).unwrap_or(u16::MAX).min(
                    u16::try_from(display::text_width(&branch).saturating_sub(1))
                        .unwrap_or(u16::MAX),
                ),
                self.directory.height,
            );
        }
        let label = format!("{visible}{branch}");
        // A click only copies from the columns the label covers; the blank tail of
        // the row is not text. Graphemes are measured like the renderer does.
        app.path_text_width = u16::try_from(display::text_width(&label))
            .unwrap_or(u16::MAX)
            .min(u16::try_from(left_width).unwrap_or(u16::MAX))
            .min(self.directory.width);
        frame.render_widget(
            Paragraph::new(label).style(Theme::style(Role::Path)),
            Rect::new(
                self.directory.x,
                self.directory.y,
                u16::try_from(left_width).unwrap_or(u16::MAX),
                self.directory.height,
            ),
        );
        if let Some(warning) = warning {
            frame.render_widget(
                Paragraph::new(warning).style(Theme::style(Role::FullAccess)),
                Rect::new(
                    self.directory
                        .x
                        .saturating_add(u16::try_from(warning_start).unwrap_or(u16::MAX)),
                    self.directory.y,
                    u16::try_from(warning_width).unwrap_or(u16::MAX),
                    self.directory.height,
                ),
            );
        }
    }
}

/// Also drawn after modal layers so an exit confirmation never gets covered.
pub(super) fn draw_exit_hint(frame: &mut Frame, app: &mut App) -> bool {
    if !app.exit_pending(std::time::Instant::now()) {
        return false;
    }
    let directory = InputLayout::new(frame.area(), 1, false).directory;
    app.path_text_width = 0;
    app.branch_area = Rect::default();
    frame.render_widget(Block::default().style(Theme::text()), directory);
    frame.render_widget(
        Paragraph::new("Press Ctrl+D again to exit").style(Theme::style(Role::Path)),
        directory,
    );
    true
}

/// Keep at most `width` display columns of `text`.
fn clip(text: &str, width: usize) -> String {
    let mut clipped = String::new();
    let mut used = 0;
    for grapheme in text.graphemes(true) {
        let next = UnicodeWidthStr::width(grapheme);
        if used + next > width {
            break;
        }
        clipped.push_str(grapheme);
        used += next;
    }
    clipped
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
    area.set_cursor_style(caret_style());
    area.set_cursor_line_style(Theme::panel());
    area.set_placeholder_style(Theme::muted());
    // Resolve both selection channels together; reverse terminal defaults when
    // the palette is unknown instead of guessing a light-blue background.
    area.set_selection_style(Theme::overlay(Role::InputSelection));
    area.set_block(
        Block::default()
            .style(Theme::panel())
            .padding(Padding::horizontal(HORIZONTAL_PADDING)),
    );
}

pub(super) fn editor_rows(editor: &TextArea<'_>, width: u16) -> usize {
    let text = text_area_of(width);
    let wrapped = wrapped_rows(editor, text);
    // A caret at the wrap point has no cell of its own in the row it follows.
    // Show it at the start of the next row, reserving that row before the next
    // glyph wraps into it, so the panel never grows twice for one line.
    if wrapped.caret_col >= text {
        wrapped.rows.max(wrapped.caret_row + 2)
    } else {
        wrapped.rows
    }
}

/// Columns the editor wraps text at, from the width of the panel row it fills.
fn text_area_of(width: u16) -> usize {
    usize::from(width.saturating_sub(HORIZONTAL_PADDING * 2).max(1))
}

/// Wrapped rows of the whole text, and the caret's row and column within them.
struct Wrapped {
    rows: usize,
    caret_row: usize,
    caret_col: usize,
}

/// Count rows like `TextArea`'s Glyph wrapping, not Paragraph's word wrapping, which can
/// discard spaces. Each grapheme is measured intact and tabs expand from the start of their
/// visual row. The caret is tracked in the same walk, so the layout and the caret agree
/// even before the widget has rendered the text at a new width.
fn wrapped_rows(editor: &TextArea<'_>, width: usize) -> Wrapped {
    let cursor = editor.cursor();
    let (cursor_line, cursor_chars) = (cursor.0, cursor.1);
    let mut wrapped = Wrapped {
        rows: 0,
        caret_row: 0,
        caret_col: 0,
    };
    for (index, text) in editor.lines().iter().enumerate() {
        let mut rows = 0;
        let mut column = 0;
        let mut has_grapheme = false;
        let mut chars = 0;
        let mut caret = None;
        for grapheme in text.graphemes(true) {
            if index == cursor_line && caret.is_none() && chars >= cursor_chars {
                caret = Some((rows, column));
            }
            let mut next = editor_column(grapheme, column, editor.tab_length());
            if has_grapheme && next > width {
                rows += 1;
                next = editor_column(grapheme, 0, editor.tab_length());
            }
            column = next;
            has_grapheme = true;
            chars += grapheme.chars().count();
        }
        if index == cursor_line && caret.is_none() {
            caret = Some((rows, column));
        }
        if let Some((row, col)) = caret {
            wrapped.caret_row = wrapped.rows + row;
            wrapped.caret_col = col;
        }
        wrapped.rows += rows + 1;
    }
    wrapped
}

/// The caret cell, filled in when the editor left it empty.
fn draw_caret(frame: &mut Frame, position: Position) {
    let cell = &mut frame.buffer_mut()[position];
    // A cell holding text is already marked by the editor's own cursor style.
    if cell.symbol() == " " {
        cell.set_style(caret_style());
    }
}

fn caret_style() -> ratatui::style::Style {
    Theme::panel().add_modifier(Modifier::REVERSED)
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
    let Some(mut overshoot) = scroll_overshoot(editor, area, rows) else {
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
fn scroll_overshoot(editor: &TextArea<'_>, area: Rect, rows: usize) -> Option<usize> {
    let text = text_area(editor, area)?;
    let (top, _) = editor.scroll_offset();
    let drawn = editor.screen_cursor().row.saturating_sub(usize::from(top));
    let last_top = rows.saturating_sub(usize::from(text.height));
    let limit = usize::from(text.height.saturating_sub(1)).saturating_sub(drawn);
    Some(usize::from(top).saturating_sub(last_top).min(limit)).filter(|overshoot| *overshoot > 0)
}

/// Flip a half-block paired with the terminal's default background so the
/// visible color renders via the background channel (using `REVERSED`), while
/// the empty half stays the true default background (`49m`). On macOS
/// Terminal.app, dark foregrounds drawn directly on `49m` are brightened,
/// whereas reversed cells keep both halves exact across terminals, SSH, and tmux.
pub(super) fn half_block(symbol: &str, color: Color, surface: Color) -> (&str, Style) {
    if color != Color::Reset && surface == Color::Reset {
        let flipped = match symbol {
            "▀" => "▄",
            "▄" => "▀",
            other => other,
        };
        return (
            flipped,
            Style::default()
                .fg(color)
                .bg(surface)
                .add_modifier(Modifier::REVERSED),
        );
    }
    (symbol, Style::default().fg(color).bg(surface))
}

/// Half-block row blending one panel edge into the surface beyond it. `▀` fills
/// the upper half with the panel background, as a panel closing downward does;
/// `▄` fills the lower half, as a panel opening upward does.
pub(super) fn draw_edge(frame: &mut Frame, area: Rect, symbol: &str) {
    let panel_background = Theme::panel()
        .bg
        .expect("input background must be resolved");
    let surface = Theme::text()
        .bg
        .expect("surface background must be defined");
    // Reset as a foreground means the terminal's default *text* color, not
    // its background. With no palette reply yet, a half block would become a
    // bright line instead of a panel edge. Leave that row blank until known.
    let (symbol, style) = if panel_background == Color::Reset {
        (" ", Style::default().fg(panel_background).bg(surface))
    } else {
        half_block(symbol, panel_background, surface)
    };
    frame.render_widget(
        Paragraph::new(symbol.repeat(usize::from(area.width))).style(style),
        area,
    );
}

fn context_label(app: &App) -> Line<'static> {
    let state = &app.state;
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
    let state = &app.state;
    let thinking_label = if state.thinking_label.is_empty() {
        &state.thinking_level
    } else {
        &state.thinking_label
    };
    let thinking = if thinking_label == "off" {
        String::new()
    } else {
        format!(" · {thinking_label}")
    };
    let right = {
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

/// Cells the editor draws text into, inside its block borders and padding.
fn text_area(editor: &TextArea<'_>, area: Rect) -> Option<Rect> {
    let inner = editor.block().map_or(area, |block| block.inner(area));
    (!inner.is_empty()).then_some(inner)
}

/// Screen cell of the editor's cursor.
///
/// The cell cannot be found by scanning the drawn buffer: `TextArea` keeps the
/// caret one column past a row that a glyph exactly fills, and the paragraph
/// clips that column. Reading the widget's own scroll offset and cursor keeps
/// the hardware cursor, and the input method's candidate window placed at it,
/// on the input line instead of losing it.
pub(super) fn cursor_position(editor: &TextArea<'_>, area: Rect) -> Option<Position> {
    let text = text_area(editor, area)?;
    let (top_row, top_col) = editor.scroll_offset();
    let cursor = editor.screen_cursor();
    let row = cursor.row.saturating_sub(usize::from(top_row));
    if row >= usize::from(text.height) {
        return None;
    }
    let col = cursor.col.saturating_sub(usize::from(top_col));
    let row = u16::try_from(row).unwrap_or(u16::MAX);
    if col >= usize::from(text.width) {
        // The caret sits one column past a row that a glyph exactly fills, so
        // it belongs at the start of the row below. A viewport showing no row
        // below leaves only the last column of its own row.
        return Some(if row + 1 < text.height {
            Position::new(text.x, text.y + row + 1)
        } else {
            Position::new(text.right() - 1, text.y + row)
        });
    }
    Some(Position::new(
        text.x
            .saturating_add(u16::try_from(col).unwrap_or(u16::MAX)),
        text.y.saturating_add(row),
    ))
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
                    let wrapped = wrapped_rows(&editor, text_area_of(width));
                    assert_eq!(
                        wrapped.rows,
                        editor.screen_cursor().row + 1,
                        "text={text:?}, width={width}, tab_length={tab_length}",
                    );
                    // A caret with no cell of its own at the wrap point reserves
                    // the row it moves to.
                    let reserved = usize::from(wrapped.caret_col >= text_area_of(width));
                    assert_eq!(
                        editor_rows(&editor, width),
                        wrapped.rows + reserved,
                        "text={text:?}, width={width}, tab_length={tab_length}",
                    );
                }
            }
        }
    }

    #[test]
    fn selection_style_binds_the_input_selection_role_and_keeps_selected_text_colors() {
        let selection = Theme::overlay(Role::InputSelection);
        assert_eq!(selection.fg, Some(Color::Reset));
        assert_eq!(selection.bg, Some(Color::Reset));
        assert!(selection.add_modifier.contains(Modifier::REVERSED));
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
            assert_eq!(cell.fg, selection.fg.unwrap());
            assert_eq!(cell.bg, selection.bg.unwrap());
            assert!(cell.modifier.contains(Modifier::REVERSED));
        }
        // Outside the selection the editor keeps the panel's own surface.
        assert_eq!(
            buffer[(HORIZONTAL_PADDING + 10, 0)].bg,
            Theme::panel().bg.unwrap()
        );
    }

    #[test]
    fn half_block_reverses_only_concrete_colors_against_default_background() {
        let panel = Color::Indexed(236);
        let concrete_surface = Color::Indexed(234);

        let (glyph, style) = half_block("▄", panel, Color::Reset);
        assert_eq!(glyph, "▀");
        assert_eq!(style.fg, Some(panel));
        assert_eq!(style.bg, Some(Color::Reset));
        assert!(style.add_modifier.contains(Modifier::REVERSED));

        let (glyph, style) = half_block("▀", panel, Color::Reset);
        assert_eq!(glyph, "▄");
        assert_eq!(style.fg, Some(panel));
        assert_eq!(style.bg, Some(Color::Reset));
        assert!(style.add_modifier.contains(Modifier::REVERSED));

        let (glyph, style) = half_block("▄", panel, concrete_surface);
        assert_eq!(glyph, "▄");
        assert_eq!(style.fg, Some(panel));
        assert_eq!(style.bg, Some(concrete_surface));
        assert!(!style.add_modifier.contains(Modifier::REVERSED));

        let (glyph, style) = half_block("▄", Color::Reset, Color::Reset);
        assert_eq!(glyph, "▄");
        assert_eq!(style.fg, Some(Color::Reset));
        assert_eq!(style.bg, Some(Color::Reset));
        assert!(!style.add_modifier.contains(Modifier::REVERSED));
    }
}
