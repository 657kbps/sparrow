use super::{
    HORIZONTAL_PADDING,
    message::MessageBlock,
    message_layout::MessageRow,
    theme::{Role, Theme},
    thinking,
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

    pub fn draw(&self, frame: &mut Frame, block: &MessageBlock) -> Option<Rect> {
        frame.render_widget(
            Block::default().style(block.style()),
            self.rect(self.from, self.to, 0, 0),
        );
        let heading_start = self.block_start + block.padding;
        if let Some(heading) = &block.heading
            && let Some(row) = self.row(heading_start)
        {
            frame.render_widget(
                Paragraph::new(heading.clone()).style(Theme::thinking()),
                row,
            );
        }

        let content_start = heading_start + usize::from(block.heading.is_some());
        let body_start = content_start + block.body_padding;
        if block.heading.is_some() && block.expanded {
            self.draw_border(
                frame,
                content_start,
                content_start + block.rows + block.body_padding * 2,
            );
        }
        self.draw_body(frame, block, body_start);
        if block.hidden > 0
            && let Some(row) = self.row(body_start + block.rows)
        {
            frame.render_widget(
                Paragraph::new(format!("… {} lines hidden", block.hidden)).style(Theme::muted()),
                row,
            );
        }

        block
            .heading
            .as_ref()
            .map(|_| self.rect(self.from, self.to, HORIZONTAL_PADDING, HORIZONTAL_PADDING))
    }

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
                Paragraph::new(symbol).style(Theme::style(Role::ThinkingBorder)),
                row,
            );
        }
    }

    fn draw_body(&self, frame: &mut Frame, block: &MessageBlock, start: usize) {
        let from = self.from.max(start);
        let to = self.to.min(start + block.rows);
        if from >= to {
            return;
        }

        let inset = HORIZONTAL_PADDING
            + if block.heading.is_some() {
                thinking::BODY_INSET
            } else {
                0
            };
        for offset in from..to {
            frame.render_widget(
                MessageRow {
                    line: block.line(offset - start),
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
