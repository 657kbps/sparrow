use super::{
    HORIZONTAL_PADDING,
    message::MessageBlock,
    message_layout::{Join, MessageRow, Wraps},
    theme::{Role, Theme},
};
use ratatui::{
    Frame,
    layout::Rect,
    widgets::{Block, Paragraph},
};

/// Intersect a virtual message with the transcript viewport, excluding its trailing gap.
pub(super) struct MessageView {
    area: Rect,
    viewport_start: usize,
    block_start: usize,
    from: usize,
    to: usize,
}

impl MessageView {
    pub fn new(
        area: Rect,
        viewport_start: usize,
        block_start: usize,
        height: usize,
    ) -> Option<Self> {
        let from = block_start.max(viewport_start);
        let to =
            (block_start + height.saturating_sub(1)).min(viewport_start + usize::from(area.height));
        (from < to).then_some(Self {
            area,
            viewport_start,
            block_start,
            from,
            to,
        })
    }

    fn rect(&self, from: usize, to: usize, inset: u16, right: u16) -> Rect {
        let x = self.area.x.saturating_add(inset.min(self.area.width));
        Rect::new(
            x,
            self.area.y + (from - self.viewport_start) as u16,
            self.area.width.saturating_sub(inset.saturating_add(right)),
            (to - from) as u16,
        )
    }

    fn row(&self, offset: usize) -> Option<Rect> {
        (offset >= self.from && offset < self.to)
            .then(|| self.rect(offset, offset + 1, HORIZONTAL_PADDING, HORIZONTAL_PADDING))
    }

    /// Draw the block and return the region its rows occupy. The caller decides which
    /// regions react to a click; the region is also what a copy compares a selection
    /// against.
    pub fn draw(&self, frame: &mut Frame, block: &MessageBlock, wraps: &mut Wraps) -> Rect {
        frame.render_widget(
            Block::default().style(block.style()),
            self.rect(self.from, self.to, 0, 0),
        );
        let heading_start = self.block_start + block.padding;
        if let Some(heading) = &block.heading
            && let Some(row) = self.row(heading_start)
        {
            frame.render_widget(Paragraph::new(heading.clone()).style(block.style()), row);
        }

        let content_start = heading_start + usize::from(block.heading.is_some());
        let body_start = content_start + block.body_padding;
        if block.expanded && block.heading.is_some() {
            self.draw_border(
                frame,
                content_start,
                body_start + block.rows() + block.body_padding,
            );
        }
        self.draw_body(frame, block, body_start, wraps);
        self.rect(self.from, self.to, HORIZONTAL_PADDING, HORIZONTAL_PADDING)
    }

    /// Both expanded kinds keep a padding row above and below the body, so the top row
    /// uses `╷`, the bottom row `╵`, and every body row stays `│`. Only the real padding
    /// edges use half lines; a viewport cut is not an edge.
    fn draw_border(&self, frame: &mut Frame, start: usize, end: usize) {
        for offset in self.from.max(start)..self.to.min(end) {
            let symbol = if offset == start {
                "╷"
            } else if offset + 1 == end {
                "╵"
            } else {
                "│"
            };
            let mut row = self.rect(offset, offset + 1, HORIZONTAL_PADDING, 0);
            row.width = row.width.min(1);
            frame.render_widget(
                Paragraph::new(symbol).style(Theme::style(Role::ToolName)),
                row,
            );
        }
    }

    fn draw_body(&self, frame: &mut Frame, block: &MessageBlock, start: usize, wraps: &mut Wraps) {
        let from = self.from.max(start);
        let to = self.to.min(start + block.rows());
        if from >= to {
            return;
        }

        let inset = HORIZONTAL_PADDING + block.body_inset;
        for offset in from..to {
            let index = offset - start;
            let join = block.join(index);
            if join != Join::Hard {
                // The terminal wrapped this row inside the logical line above it.
                wraps.push(((self.area.y + (offset - self.viewport_start) as u16), join));
            }
            if let Some(gutter) = block.gutter.get(index) {
                let mut area = self.rect(
                    offset,
                    offset + 1,
                    HORIZONTAL_PADDING + 2,
                    HORIZONTAL_PADDING,
                );
                area.width = area.width.min(block.body_inset.saturating_sub(2));
                if gutter.width() <= usize::from(area.width) {
                    frame.render_widget(
                        MessageRow {
                            line: gutter,
                            style: Theme::tool_command(),
                        },
                        area,
                    );
                } else {
                    // Clip the gutter as well as the body in very narrow terminals.
                    let gutter = super::tool::ellipsize(gutter.clone(), area.width);
                    frame.render_widget(Paragraph::new(gutter), area);
                }
            }
            frame.render_widget(
                MessageRow {
                    line: block.line(index),
                    style: block.style(),
                },
                self.rect(offset, offset + 1, inset, HORIZONTAL_PADDING),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clips_virtual_messages_and_keeps_rectangles_inside_narrow_viewports() {
        let area = Rect::new(3, 5, 1, 4);
        assert!(MessageView::new(area, 10, 0, 5).is_none());
        assert!(MessageView::new(area, 10, 14, 3).is_none());
        let view = MessageView::new(area, 10, 8, 8).unwrap();
        assert_eq!((view.from, view.to), (10, 14));
        let row = view.row(10).unwrap();
        assert_eq!(row, Rect::new(4, 5, 0, 1));
        assert!(view.row(14).is_none());
    }
}
