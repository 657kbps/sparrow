use super::{
    message_layout::{Join, Wraps},
    source_map::{Blocks, Row},
};
use ratatui::{
    buffer::Buffer,
    layout::{Position, Rect},
    style::Modifier,
};
use unicode_width::UnicodeWidthStr;

#[derive(Clone)]
struct Snapshot {
    buffer: Buffer,
    selectable: Vec<Rect>,
    /// Rows the terminal wrapped inside a logical line, sorted by row, with the join
    /// that binds each row to the one above it.
    wraps: Wraps,
    /// The blocks the frame drew, in row order: what each of their rows stands for.
    blocks: Blocks,
}

impl Snapshot {
    /// Whether the position is one the selection paints and copies.
    fn allows(&self, position: Position) -> bool {
        self.selectable_at(position)
            && !self.heading(position.y)
            && !self.blocks.iter().any(|block| {
                block.body.contains(&position.y) && block.content_x.is_some_and(|x| position.x < x)
            })
    }

    /// Whether a drag may open at the position. A drag that opens on the heading of a card
    /// asks for the rows below it, so opening there is allowed while the row itself stays
    /// out of the selection.
    fn startable(&self, position: Position) -> bool {
        self.selectable_at(position)
    }

    /// Whether the position is inside one of the areas the frame left to the user.
    fn selectable_at(&self, position: Position) -> bool {
        self.buffer.area.contains(position)
            && self.selectable.iter().any(|area| area.contains(position))
    }

    /// Whether the row at `y` is the heading a block draws above its body: the name of a
    /// tool card, the state of a thought. A block writes those itself, so they are not the
    /// message: a selection neither paints them nor copies them.
    fn heading(&self, y: u16) -> bool {
        self.blocks
            .iter()
            .any(|block| block.block.contains(&y) && !block.body.contains(&y))
            && !self.blank_row(y)
    }

    /// Whether the row holds no characters of its own: the space the layout keeps.
    fn blank_row(&self, y: u16) -> bool {
        (self.buffer.area.x..self.buffer.area.right())
            .all(|x| self.buffer[(x, y)].symbol().trim().is_empty())
    }

    /// How the row at `y` continues the row above it. Rows the terminal did not wrap
    /// start a new logical line.
    fn join(&self, y: u16) -> Join {
        self.wraps
            .binary_search_by_key(&y, |&(row, _)| row)
            .map_or(Join::Hard, |index| self.wraps[index].1)
    }

    /// Whether any column of row `y` is the user's to select.
    fn reachable(&self, y: u16) -> bool {
        (self.buffer.area.x..self.buffer.area.right()).any(|x| self.allows((x, y).into()))
    }

    /// The first and last column of row `y` that shows text, when it shows any.
    fn content(&self, y: u16) -> Option<(u16, u16)> {
        let mut found: Option<(u16, u16)> = None;
        for x in self.buffer.area.x..self.buffer.area.right() {
            if !self.allows((x, y).into()) || self.buffer[(x, y)].symbol().trim().is_empty() {
                continue;
            }
            found = Some(match found {
                Some((first, _)) => (first, x),
                None => (x, x),
            });
        }
        found
    }

    /// What the copy does with the row at `y`: the line of the text it opens, the row the
    /// renderer drew, an empty line of the text, or the row as the frame drew it.
    ///
    /// Restore a line's Markdown only when both selection endpoints enclose all of its
    /// rendered text, including every wrapped row. Otherwise copy the selected cells:
    /// starting at a paragraph's left edge does not mean the whole paragraph is wanted.
    fn taken(&self, y: u16, start: Position, end: Position) -> Taken<'_> {
        let Some(block) = self.blocks.iter().find(|block| block.block.contains(&y)) else {
            return Taken::Shown;
        };
        // The rows a block keeps for its heading and its padding are the card it draws the
        // body in, not text: they are never copied, whether the body comes from the text
        // the block was written in or from the rows as they stand.
        if !block.body.contains(&y) {
            return Taken::Drawn;
        }
        match block.row(y) {
            Some(Row::Line(text, rows)) if self.line_is_taken(y, start, end, rows) => {
                Taken::Text(text, u16::try_from(rows).unwrap_or(u16::MAX))
            }
            Some(Row::Blank) => Taken::Blank,
            Some(Row::Drawn) => Taken::Drawn,
            _ => Taken::Shown,
        }
    }

    /// Whether the selection takes the line that opens at the row `y` and takes `rows`
    /// rows as it was written rather than as the frame drew it.
    fn line_is_taken(&self, y: u16, start: Position, end: Position, rows: usize) -> bool {
        // A drag that opens on the row opens at its text: one that opens inside the text
        // asks for the part of the row the layout shows.
        if y == start.y && self.content(y).is_some_and(|(first, _)| start.x > first) {
            return false;
        }
        let Some(last_row) = rows
            .checked_sub(1)
            .and_then(|offset| u16::try_from(offset).ok())
            .and_then(|offset| y.checked_add(offset))
        else {
            return false;
        };
        // Do not expand a partial last row, or a selection ending before the remaining
        // wraps (including text clipped below the viewport), to the source paragraph.
        if last_row > end.y
            || (last_row == end.y && self.content(last_row).is_some_and(|(_, last)| end.x < last))
        {
            return false;
        }
        // A row the user cannot reach is not part of the selection: a line with a row under
        // a popup keeps the rows it shows.
        (y..=last_row).all(|row| self.reachable(row))
    }
}

/// What a copy does with one row of the screen.
enum Taken<'a> {
    /// The line of the text the row opens, as it was written, and the rows it takes.
    Text(&'a str, u16),
    /// A line of the text that holds nothing: a copy keeps it as an empty line.
    Blank,
    /// A row the renderer drew: not text at all.
    Drawn,
    /// The row as the frame drew it.
    Shown,
}

#[derive(Default)]
pub struct Selection {
    screen: Option<Snapshot>,
    frozen: Option<Snapshot>,
    anchor: Option<Position>,
    end: Option<Position>,
    dragging: bool,
}

impl Selection {
    pub(super) fn capture(
        &mut self,
        buffer: &Buffer,
        selectable: Vec<Rect>,
        mut wraps: Wraps,
        blocks: Blocks,
    ) {
        // Lookups binary-search the rows, so they are ordered here, once.
        wraps.sort_unstable_by_key(|(row, _)| *row);
        self.screen = Some(Snapshot {
            buffer: buffer.clone(),
            selectable,
            wraps,
            blocks,
        });
    }

    pub fn clear(&mut self) {
        self.anchor = None;
        self.end = None;
        self.frozen = None;
        self.dragging = false;
    }

    pub fn start(&mut self, position: Position) {
        self.clear();
        if self
            .screen
            .as_ref()
            .is_some_and(|screen| screen.startable(position))
        {
            self.anchor = Some(position);
            self.end = Some(position);
            self.frozen = self.screen.clone();
        }
    }

    pub fn drag(&mut self, position: Position) {
        if self
            .anchor
            .is_some_and(|anchor| anchor != position || self.dragging)
            && self
                .frozen
                .as_ref()
                .is_some_and(|screen| screen.buffer.area.contains(position))
        {
            self.end = Some(position);
            self.dragging = true;
        }
    }

    pub fn finish(&mut self, position: Position) -> Option<String> {
        self.anchor?;
        if self.dragging {
            self.drag(position);
            let text = self.text();
            self.frozen = None;
            self.dragging = false;
            return (!text.is_empty()).then_some(text);
        }
        self.clear();
        None
    }

    pub fn frozen(&self) -> Option<&Buffer> {
        if self.dragging {
            self.frozen.as_ref().map(|screen| &screen.buffer)
        } else {
            None
        }
    }

    pub fn is_dragging(&self) -> bool {
        self.dragging
    }

    fn bounds(&self) -> Option<(Position, Position)> {
        let (start, end) = (self.anchor?, self.end?);
        if start == end {
            return None;
        }
        Some(if (start.y, start.x) <= (end.y, end.x) {
            (start, end)
        } else {
            (end, start)
        })
    }

    pub fn highlight(&self, buffer: &mut Buffer) {
        let Some((start, end)) = self.bounds() else {
            return;
        };
        let Some(screen) = self.frozen.as_ref().or(self.screen.as_ref()) else {
            return;
        };
        for y in start.y..=end.y {
            for x in buffer.area.x..buffer.area.right() {
                if (y > start.y || x >= start.x)
                    && (y < end.y || x <= end.x)
                    && buffer.area.contains((x, y).into())
                    && screen.allows((x, y).into())
                {
                    buffer[(x, y)].modifier.insert(Modifier::REVERSED);
                }
            }
        }
    }

    /// The selected text, with the breaks the terminal added taken back out.
    ///
    /// A row that continues the row above it (the width wrapped one logical line) is
    /// joined to it instead of starting a new line, and its leading whitespace is the
    /// indentation the layout gave the continuation, not text. A dropped space
    /// between two wrapped words is put back by the row's join. The lines of a block the
    /// selection takes whole are copied from the text the block was rendered from, so
    /// the Markdown it was written in survives instead of the rows that dropped its
    /// markers.
    fn text(&self) -> String {
        let Some(screen) = self.frozen.as_ref().or(self.screen.as_ref()) else {
            return String::new();
        };
        let Some((start, end)) = self.bounds() else {
            return String::new();
        };
        let mut lines: Vec<String> = Vec::new();
        let mut line = String::new();
        let mut open = false;
        // Blank rows around a block whose text was copied are the space the layout keeps
        // around it, not text it begins or ends with: they do not become empty lines.
        let mut gap = false;
        let mut y = start.y;
        while y <= end.y {
            let taken = screen.taken(y, start, end);
            if !matches!(taken, Taken::Shown) {
                // The line the rows were written as replaces the rows the frame drew for it.
                if open {
                    if !line.trim().is_empty() {
                        lines.push(line.trim_end().to_owned());
                    }
                    line.clear();
                    open = false;
                }
                match taken {
                    Taken::Text(text, rows) => {
                        lines.push(text.to_owned());
                        gap = true;
                        y = y.saturating_add(rows);
                    }
                    Taken::Blank => {
                        lines.push(String::new());
                        gap = true;
                        y += 1;
                    }
                    _ => y += 1,
                }
                continue;
            }
            let join = screen.join(y);
            let (covered, row) = row_text(screen, start, end, y, join);
            if gap && covered && row.trim().is_empty() {
                y += 1;
                continue;
            }
            gap = false;
            if join == Join::Hard {
                // A new logical line closes the rows the wrap above accumulated.
                if open {
                    lines.push(line.trim_end().to_owned());
                }
                line = row;
                open = covered;
            } else if covered {
                // The rows are one logical line: drop the padding the row above
                // ended with and put back the space the wrap dropped with it.
                line.truncate(line.trim_end().len());
                if join == Join::Space && !line.is_empty() {
                    line.push(' ');
                }
                line.push_str(&row);
                open = true;
            }
            y += 1;
        }
        if open {
            lines.push(line.trim_end().to_owned());
        }
        // Blank rows at the ends of a selection are the space the layout keeps around the
        // blocks, never a line of the text: a copy does not begin or end with an empty one.
        let first = lines.iter().position(|line| !line.is_empty());
        let last = lines.iter().rposition(|line| !line.is_empty());
        if let (Some(first), Some(last)) = (first, last) {
            lines.truncate(last + 1);
            lines.drain(..first);
        } else {
            lines.clear();
        }
        lines.join("\n")
    }
}

/// The cells of row `y` the selection covers, and whether it covers any.
///
/// Only a wrapped row the selection covers from its left edge loses its leading
/// whitespace: it is the indentation the layout gave the continuation.
fn row_text(
    screen: &Snapshot,
    start: Position,
    end: Position,
    y: u16,
    join: Join,
) -> (bool, String) {
    let buffer = &screen.buffer;
    let mut leading = join != Join::Hard && y > start.y;
    let mut covered = false;
    let mut text = String::new();
    let mut x = buffer.area.x;
    while x < buffer.area.right() {
        let symbol = buffer[(x, y)].symbol();
        let width = UnicodeWidthStr::width(symbol).max(1) as u16;
        if (y > start.y || x.saturating_add(width) > start.x)
            && (y < end.y || x <= end.x)
            && screen.allows((x, y).into())
        {
            covered = true;
            if !leading || !symbol.trim().is_empty() {
                leading = false;
                text.push_str(symbol);
            }
        }
        x = x.saturating_add(width);
    }
    (covered, text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::{
        message_layout::MessageLayout,
        source_map::{BlockRows, BlockSource, Blocks},
    };
    use ratatui::text::{Line, Text};
    use std::sync::Arc;

    fn select(
        buffer: &Buffer,
        wraps: Vec<(u16, Join)>,
        from: (u16, u16),
        to: (u16, u16),
    ) -> Option<String> {
        select_blocks(buffer, wraps, Vec::new(), from, to)
    }

    /// The text a drag over the given rows copies.
    fn select_blocks(
        buffer: &Buffer,
        wraps: Vec<(u16, Join)>,
        blocks: Blocks,
        from: (u16, u16),
        to: (u16, u16),
    ) -> Option<String> {
        let mut selection = Selection::default();
        selection.capture(buffer, vec![buffer.area], wraps, blocks);
        selection.start(from.into());
        selection.drag(to.into());
        selection.finish(to.into())
    }

    #[test]
    fn copies_visible_lines_in_both_directions_and_preserves_wide_symbols() {
        let mut buffer = Buffer::empty(ratatui::layout::Rect::new(0, 0, 8, 2));
        buffer.set_string(0, 0, "AＡB", ratatui::style::Style::default());
        buffer.set_string(0, 1, "hello", ratatui::style::Style::default());
        let mut selection = Selection::default();
        selection.capture(&buffer, vec![buffer.area], Vec::new(), Vec::new());
        selection.start((4, 1).into());
        selection.drag((1, 0).into());
        assert_eq!(selection.finish((1, 0).into()).unwrap(), "ＡB\nhello");
        selection.start((0, 0).into());
        assert!(selection.finish((0, 0).into()).is_none());
    }

    #[test]
    fn wrapped_rows_are_joined_back_with_the_space_the_wrap_dropped() {
        let mut buffer = Buffer::empty(ratatui::layout::Rect::new(0, 0, 10, 3));
        buffer.set_string(0, 0, "hello", ratatui::style::Style::default());
        buffer.set_string(0, 1, "world this", ratatui::style::Style::default());
        buffer.set_string(0, 2, "is mine", ratatui::style::Style::default());
        let wraps = vec![(1, Join::Space), (2, Join::Space)];
        assert_eq!(
            select(&buffer, wraps, (0, 0), (9, 2)).unwrap(),
            "hello world this is mine"
        );
    }

    #[test]
    fn cjk_wraps_are_joined_without_a_space_and_drop_the_row_indent() {
        let mut buffer = Buffer::empty(ratatui::layout::Rect::new(0, 0, 10, 2));
        buffer.set_string(0, 0, "春眠不觉晓", ratatui::style::Style::default());
        // The second row is indented so the continuation aligns with the body.
        buffer.set_string(0, 1, "  处处闻啼", ratatui::style::Style::default());
        let wraps = vec![(1, Join::Glue)];
        assert_eq!(
            select(&buffer, wraps, (0, 0), (9, 1)).unwrap(),
            "春眠不觉晓处处闻啼"
        );
    }

    #[test]
    fn a_wrapped_row_keeps_its_leading_whitespace_when_the_wrap_point_is_selected_from() {
        let mut buffer = Buffer::empty(ratatui::layout::Rect::new(0, 0, 10, 2));
        buffer.set_string(0, 0, "first row ", ratatui::style::Style::default());
        buffer.set_string(0, 1, "  second", ratatui::style::Style::default());
        let wraps = vec![(1, Join::Glue)];
        // The selection starts inside the second row: its columns are content.
        assert_eq!(select(&buffer, wraps, (1, 1), (8, 1)).unwrap(), " second");
    }

    /// A block as a frame reports it: the text a message was written in, the body it was
    /// rendered into, and the screen rows the block and that body take.
    fn block(text: &str, body: &MessageLayout, rows: (u16, u16)) -> Blocks {
        vec![BlockRows {
            block: rows.0..rows.1,
            body: rows.0..rows.1,
            first: 0,
            content_x: None,
            source: Some(BlockSource::new(Arc::from(text), body)),
        }]
    }

    /// The body of a message whose rows are `rows`, each one a line of the text.
    fn body(rows: &[&str]) -> MessageLayout {
        layout(rows, &[])
    }

    /// The body of a message whose rows are all one line: a line wider than the width,
    /// or a wrapped list item, joined back the way the rows say.
    fn layout(rows: &[&str], joins: &[Join]) -> MessageLayout {
        let rendered = Text::from(
            rows.iter()
                .map(|row| Line::from(row.to_string()))
                .collect::<Vec<_>>(),
        );
        MessageLayout::joined(rendered, 40, joins)
    }

    #[test]
    fn whole_lines_of_a_block_are_copied_as_they_were_written() {
        let mut buffer = Buffer::empty(ratatui::layout::Rect::new(0, 0, 10, 3));
        // The rows a heading and a paragraph render into, without their markers.
        buffer.set_string(0, 0, "Title", ratatui::style::Style::default());
        buffer.set_string(0, 2, "A bold claim", ratatui::style::Style::default());
        let sources = block(
            "# Title\n\nA **bold** claim",
            &body(&["Title", "", "A bold claim"]),
            (0, 3),
        );
        // A drag down the block's left edge, ending on its last row.
        let text = select_blocks(&buffer, Vec::new(), sources.clone(), (0, 0), (9, 2));
        assert_eq!(text.unwrap(), "# Title\n\nA **bold** claim");
        // Part of a block is enough: the lines the selection takes come back as they were
        // written, and the ones it leaves out stay out.
        let text = select_blocks(&buffer, Vec::new(), sources, (0, 1), (9, 2));
        assert_eq!(text.unwrap(), "A **bold** claim");
    }

    #[test]
    fn a_selection_that_starts_inside_a_line_keeps_that_row_as_shown() {
        let mut buffer = Buffer::empty(ratatui::layout::Rect::new(0, 0, 12, 3));
        buffer.set_string(0, 0, "Title", ratatui::style::Style::default());
        buffer.set_string(0, 2, "A bold claim", ratatui::style::Style::default());
        let sources = block(
            "# Title\n\nA **bold** claim",
            &body(&["Title", "", "A bold claim"]),
            (0, 3),
        );
        // The drag starts inside the first row: it asks for a part of that row, not for
        // the line the row shows. The lines below it are taken whole.
        let text = select_blocks(&buffer, Vec::new(), sources, (2, 0), (11, 2));
        assert_eq!(text.unwrap(), "tle\n\nA **bold** claim");
        // Starting inside a *line* the rows above it are part of is the same, from below.
        let mut buffer = Buffer::empty(ratatui::layout::Rect::new(0, 0, 10, 2));
        buffer.set_string(0, 0, "A long pa", ratatui::style::Style::default());
        buffer.set_string(0, 1, "ragraph", ratatui::style::Style::default());
        let sources = block(
            "A long paragraph",
            &layout(&["A long pa", "ragraph"], &[Join::Hard, Join::Space]),
            (0, 2),
        );
        let text = select_blocks(&buffer, vec![(1, Join::Space)], sources, (0, 1), (9, 1));
        assert_eq!(text.unwrap(), "ragraph");
    }

    #[test]
    fn partial_wrapped_lines_copy_only_selected_cells_in_both_directions() {
        let source = "**selected** and the rest of the paragraph";
        let mut buffer = Buffer::empty(Rect::new(0, 0, 40, 2));
        buffer.set_string(0, 0, "selected", ratatui::style::Style::default());
        buffer.set_string(
            0,
            1,
            "and the rest of the paragraph",
            ratatui::style::Style::default(),
        );
        let sources = block(
            source,
            &layout(
                &["selected", "and the rest of the paragraph"],
                &[Join::Hard, Join::Space],
            ),
            (0, 2),
        );
        for (end, expected) in [
            ((7, 0), "selected"),
            ((6, 1), "selected and the"),
            ((39, 1), source),
        ] {
            for (from, to) in [((0, 0), end), (end, (0, 0))] {
                assert_eq!(
                    select_blocks(&buffer, vec![(1, Join::Space)], sources.clone(), from, to)
                        .as_deref(),
                    Some(expected),
                    "selection {from:?} -> {to:?}"
                );
            }
        }
    }

    #[test]
    fn a_wrapped_line_clipped_by_the_viewport_does_not_copy_hidden_text() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 10, 2));
        buffer.set_string(0, 0, "first", ratatui::style::Style::default());
        buffer.set_string(0, 1, "second", ratatui::style::Style::default());
        let sources = block(
            "**first second hidden**",
            &layout(
                &["first", "second", "hidden"],
                &[Join::Hard, Join::Space, Join::Space],
            ),
            (0, 2),
        );
        assert_eq!(
            select_blocks(&buffer, vec![(1, Join::Space)], sources, (0, 0), (9, 1)).as_deref(),
            Some("first second")
        );
    }

    #[test]
    fn a_wrapped_row_of_a_list_item_is_part_of_its_line() {
        let mut buffer = Buffer::empty(ratatui::layout::Rect::new(0, 0, 12, 2));
        // A list item too long for the width: the layout indents the row it wraps into,
        // and the indent is not text the line was written with.
        buffer.set_string(0, 0, "- item text", ratatui::style::Style::default());
        buffer.set_string(0, 1, "  that goes", ratatui::style::Style::default());
        let sources = block(
            "- **item** text that goes",
            &layout(&["- item text", "  that goes"], &[Join::Hard, Join::Space]),
            (0, 2),
        );
        let text = select_blocks(
            &buffer,
            vec![(1, Join::Space)],
            sources.clone(),
            (0, 0),
            (0, 1),
        );
        assert_eq!(text.unwrap(), "- item text");
        let text = select_blocks(&buffer, vec![(1, Join::Space)], sources, (0, 0), (11, 1));
        assert_eq!(text.unwrap(), "- **item** text that goes");
    }

    #[test]
    fn a_sideways_selection_inside_one_row_keeps_that_part_of_the_line() {
        let mut buffer = Buffer::empty(ratatui::layout::Rect::new(0, 0, 10, 1));
        buffer.set_string(0, 0, "Title", ratatui::style::Style::default());
        let sources = block("# Title", &body(&["Title"]), (0, 1));
        let text = select_blocks(&buffer, Vec::new(), sources.clone(), (0, 0), (3, 0));
        assert_eq!(text.unwrap(), "Titl");
        // The whole row: the line it shows comes back as it was written.
        let text = select_blocks(&buffer, Vec::new(), sources, (0, 0), (9, 0));
        assert_eq!(text.unwrap(), "# Title");
    }

    #[test]
    fn the_blank_rows_below_a_copied_block_do_not_become_empty_lines() {
        let mut buffer = Buffer::empty(ratatui::layout::Rect::new(0, 0, 10, 4));
        buffer.set_string(0, 1, "Title", ratatui::style::Style::default());
        let sources = block("# Title", &body(&["Title"]), (1, 2));
        let text = select_blocks(&buffer, Vec::new(), sources, (0, 1), (0, 3));
        assert_eq!(text.unwrap(), "# Title");
        // The blank rows above it are the layout's space too.
        let mut buffer = Buffer::empty(ratatui::layout::Rect::new(0, 0, 10, 3));
        buffer.set_string(0, 2, "Title", ratatui::style::Style::default());
        let sources = block("# Title", &body(&["Title"]), (2, 3));
        let text = select_blocks(&buffer, Vec::new(), sources.clone(), (0, 0), (0, 2));
        assert_eq!(text.unwrap(), "T");
        let text = select_blocks(&buffer, Vec::new(), sources, (0, 0), (9, 2));
        assert_eq!(text.unwrap(), "# Title");
    }

    #[test]
    fn a_line_that_cannot_be_found_in_the_text_keeps_the_rows_it_was_rendered_as() {
        let mut buffer = Buffer::empty(ratatui::layout::Rect::new(0, 0, 10, 1));
        // The renderer elided part of the line: the rows no longer say how it was
        // written, so they are what a copy keeps.
        buffer.set_string(0, 0, "some other", ratatui::style::Style::default());
        let sources = block("the text behind it", &body(&["some other"]), (0, 1));
        let text = select_blocks(&buffer, Vec::new(), sources, (0, 0), (9, 0));
        assert_eq!(text.unwrap(), "some other");
    }

    #[test]
    fn the_heading_a_block_draws_is_the_card_around_its_body() {
        let mut buffer = Buffer::empty(ratatui::layout::Rect::new(0, 0, 12, 3));
        buffer.set_string(0, 0, "$ Shell ls", ratatui::style::Style::default());
        buffer.set_string(0, 2, "one", ratatui::style::Style::default());
        let blocks = vec![BlockRows {
            block: 0..3,
            body: 2..3,
            first: 0,
            content_x: None,
            source: Some(BlockSource::new(Arc::from("one\ntwo"), &body(&["one"]))),
        }];
        // The heading is the card the block draws: a drag over it copies nothing at all.
        assert_eq!(
            select_blocks(&buffer, Vec::new(), blocks.clone(), (0, 0), (9, 0)),
            None
        );
        // A drag that opens on it asks for the body below it, which comes back as written.
        assert_eq!(
            select_blocks(&buffer, Vec::new(), blocks.clone(), (0, 0), (9, 2)).unwrap(),
            "one"
        );
        // The selection paints the body and leaves the heading alone.
        let mut selection = Selection::default();
        selection.capture(&buffer, vec![buffer.area], Vec::new(), blocks);
        selection.start((0, 0).into());
        selection.drag((9, 2).into());
        let mut painted = buffer.clone();
        selection.highlight(&mut painted);
        assert!(
            !painted[(0, 0)].modifier.contains(Modifier::REVERSED),
            "the heading is the card, not part of the selection"
        );
        assert!(painted[(0, 2)].modifier.contains(Modifier::REVERSED));
    }

    #[test]
    fn a_line_with_a_row_the_user_cannot_reach_keeps_the_rows_it_shows() {
        let mut buffer = Buffer::empty(ratatui::layout::Rect::new(0, 0, 10, 2));
        buffer.set_string(0, 0, "A long pa", ratatui::style::Style::default());
        buffer.set_string(0, 1, "ragraph", ratatui::style::Style::default());
        let mut selection = Selection::default();
        // Only the first row is selectable: a popup covers the rest of the line.
        selection.capture(
            &buffer,
            vec![Rect::new(0, 0, 10, 1)],
            vec![(1, Join::Space)],
            block(
                "A long paragraph",
                &layout(&["A long pa", "ragraph"], &[Join::Hard, Join::Space]),
                (0, 2),
            ),
        );
        selection.start((0, 0).into());
        selection.drag((9, 1).into());
        assert_eq!(
            selection.finish((9, 1).into()).unwrap(),
            "A long pa",
            "the hidden row is not selected, so the line keeps the row that is"
        );
    }

    #[test]
    fn a_blank_row_inside_a_line_does_not_have_to_be_selected() {
        let mut buffer = Buffer::empty(ratatui::layout::Rect::new(0, 0, 10, 4));
        // A message with a blank row between its lines.
        buffer.set_string(0, 1, "hello", ratatui::style::Style::default());
        buffer.set_string(0, 3, "world", ratatui::style::Style::default());
        let sources = block("hello\n\nworld", &body(&["hello", "", "world"]), (1, 4));
        let text = select_blocks(&buffer, Vec::new(), sources, (0, 3), (9, 3));
        assert_eq!(text.unwrap(), "world");
    }

    #[test]
    fn a_wrapped_row_that_starts_the_selection_keeps_its_leading_whitespace() {
        let mut buffer = Buffer::empty(ratatui::layout::Rect::new(0, 0, 10, 2));
        buffer.set_string(0, 0, "first row ", ratatui::style::Style::default());
        buffer.set_string(0, 1, "  second", ratatui::style::Style::default());
        let wraps = vec![(1, Join::Space)];
        assert_eq!(select(&buffer, wraps, (2, 1), (8, 1)).unwrap(), "second");
    }

    fn inset_block(text: &str, body: &MessageLayout, rows: (u16, u16), content_x: u16) -> Blocks {
        vec![BlockRows {
            block: rows.0..rows.1,
            body: rows.0..rows.1,
            first: 0,
            content_x: Some(content_x),
            source: Some(BlockSource::new(Arc::from(text), body)),
        }]
    }

    #[test]
    fn partial_and_multiline_selection_exclude_border_and_gutter_before_content_x() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 25, 2));
        buffer.set_string(2, 0, "│", ratatui::style::Style::default());
        buffer.set_string(5, 0, "first line", ratatui::style::Style::default());
        buffer.set_string(2, 1, "│", ratatui::style::Style::default());
        buffer.set_string(5, 1, "second line", ratatui::style::Style::default());
        let blocks = inset_block(
            "first line\nsecond line",
            &body(&["first line", "second line"]),
            (0, 2),
            5,
        );

        // Whole multiline selection starting at the border column.
        let text = select_blocks(&buffer, Vec::new(), blocks.clone(), (2, 0), (20, 1));
        assert_eq!(text.unwrap(), "first line\nsecond line");

        // Partial selection on row 0 starting at border column (x=2) up to "first" (x=9).
        // Cells before content_x (x < 5) must be excluded.
        let text = select_blocks(&buffer, Vec::new(), blocks.clone(), (2, 0), (9, 0));
        assert_eq!(text.unwrap(), "first");

        // Partial selection across multiple lines: row 0 from x=8 ("st line"),
        // row 1 to x=10 ("second"). Decorative border on row 1 must not be included.
        let text = select_blocks(&buffer, Vec::new(), blocks, (8, 0), (10, 1));
        assert_eq!(text.unwrap(), "st line\nsecond");
    }

    #[test]
    fn highlight_excludes_decorative_border_and_line_numbers_before_content_x() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 25, 2));
        buffer.set_string(2, 0, "│", ratatui::style::Style::default());
        buffer.set_string(4, 0, "10", ratatui::style::Style::default());
        buffer.set_string(8, 0, "some text", ratatui::style::Style::default());
        buffer.set_string(2, 1, "│", ratatui::style::Style::default());
        buffer.set_string(4, 1, "11", ratatui::style::Style::default());
        buffer.set_string(8, 1, "more text", ratatui::style::Style::default());
        let blocks = inset_block(
            "some text\nmore text",
            &body(&["some text", "more text"]),
            (0, 2),
            8,
        );
        let mut selection = Selection::default();
        selection.capture(&buffer, vec![buffer.area], Vec::new(), blocks);
        selection.start((0, 0).into());
        selection.drag((24, 1).into());
        let mut painted = buffer.clone();
        selection.highlight(&mut painted);

        // Border and line numbers before content_x=8 must not be highlighted.
        assert!(!painted[(2, 0)].modifier.contains(Modifier::REVERSED));
        assert!(!painted[(2, 1)].modifier.contains(Modifier::REVERSED));
        assert!(!painted[(4, 0)].modifier.contains(Modifier::REVERSED));
        assert!(!painted[(5, 0)].modifier.contains(Modifier::REVERSED));
        assert!(!painted[(4, 1)].modifier.contains(Modifier::REVERSED));
        assert!(!painted[(5, 1)].modifier.contains(Modifier::REVERSED));
        assert!(!painted[(7, 0)].modifier.contains(Modifier::REVERSED));

        // Actual content starting at content_x=8 must be highlighted.
        assert!(painted[(8, 0)].modifier.contains(Modifier::REVERSED));
        assert!(painted[(16, 0)].modifier.contains(Modifier::REVERSED));
        assert!(painted[(8, 1)].modifier.contains(Modifier::REVERSED));
        assert!(painted[(16, 1)].modifier.contains(Modifier::REVERSED));
    }

    #[test]
    fn source_content_with_pipe_symbol_is_preserved_in_selection_and_highlight() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 30, 2));
        buffer.set_string(2, 0, "│", ratatui::style::Style::default());
        buffer.set_string(5, 0, "cmd │ arg │ pipe", ratatui::style::Style::default());
        buffer.set_string(2, 1, "│", ratatui::style::Style::default());
        buffer.set_string(5, 1, "data │ value", ratatui::style::Style::default());
        let blocks = inset_block(
            "cmd │ arg │ pipe\ndata │ value",
            &body(&["cmd │ arg │ pipe", "data │ value"]),
            (0, 2),
            5,
        );

        // Multiline selection preserves source content pipe symbols.
        let text = select_blocks(&buffer, Vec::new(), blocks.clone(), (0, 0), (25, 1));
        assert_eq!(text.unwrap(), "cmd │ arg │ pipe\ndata │ value");

        // Partial selection covering a source pipe, without taking the whole line.
        let text = select_blocks(&buffer, Vec::new(), blocks.clone(), (7, 0), (11, 0));
        assert_eq!(text.unwrap(), "d │ a");

        // Partial multiline selection: row 0 from x=13 ("g │ pipe"), row 1 to x=11 ("data │ ").
        let text = select_blocks(&buffer, Vec::new(), blocks.clone(), (13, 0), (11, 1));
        assert_eq!(text.unwrap(), "g │ pipe\ndata │");

        // Highlighting partial selection covering source pipe preserves highlight on source pipe
        // while excluding decorative border.
        let mut selection = Selection::default();
        selection.capture(&buffer, vec![buffer.area], Vec::new(), blocks);
        selection.start((2, 0).into());
        selection.drag((12, 0).into());
        let mut painted = buffer.clone();
        selection.highlight(&mut painted);
        assert!(!painted[(2, 0)].modifier.contains(Modifier::REVERSED));
        assert!(painted[(5, 0)].modifier.contains(Modifier::REVERSED));
        assert!(painted[(9, 0)].modifier.contains(Modifier::REVERSED)); // source pipe
    }

    #[test]
    fn drag_strictly_inside_gutter_or_border_copies_nothing_and_paints_nothing() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 2));
        buffer.set_string(2, 0, "│", ratatui::style::Style::default());
        buffer.set_string(5, 0, "hello", ratatui::style::Style::default());
        buffer.set_string(2, 1, "│", ratatui::style::Style::default());
        buffer.set_string(5, 1, "world", ratatui::style::Style::default());
        let blocks = inset_block("hello\nworld", &body(&["hello", "world"]), (0, 2), 5);

        // Drag strictly within border and gutter margin columns (x=2..4).
        let text = select_blocks(&buffer, Vec::new(), blocks.clone(), (2, 0), (4, 0));
        assert!(text.is_none());

        // Highlight within border and gutter margin paints nothing.
        let mut selection = Selection::default();
        selection.capture(&buffer, vec![buffer.area], Vec::new(), blocks);
        selection.start((2, 0).into());
        selection.drag((4, 0).into());
        let mut painted = buffer.clone();
        selection.highlight(&mut painted);
        for y in 0..2 {
            for x in 0..20 {
                assert!(!painted[(x, y)].modifier.contains(Modifier::REVERSED));
            }
        }
    }
}
