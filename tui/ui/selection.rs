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
}

impl Snapshot {
    fn allows(&self, position: Position) -> bool {
        self.buffer.area.contains(position)
            && self.selectable.iter().any(|area| area.contains(position))
    }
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
    pub fn capture(&mut self, buffer: &Buffer, selectable: Vec<Rect>) {
        self.screen = Some(Snapshot {
            buffer: buffer.clone(),
            selectable,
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
            .is_some_and(|screen| screen.allows(position))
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

    fn text(&self) -> String {
        let Some(screen) = self.frozen.as_ref().or(self.screen.as_ref()) else {
            return String::new();
        };
        let buffer = &screen.buffer;
        let Some((start, end)) = self.bounds() else {
            return String::new();
        };
        let mut lines = Vec::new();
        for y in start.y..=end.y {
            let mut line = String::new();
            let mut selected = false;
            let mut x = buffer.area.x;
            while x < buffer.area.right() {
                let symbol = buffer[(x, y)].symbol();
                let width = UnicodeWidthStr::width(symbol).max(1) as u16;
                if (y > start.y || x.saturating_add(width) > start.x)
                    && (y < end.y || x <= end.x)
                    && screen.allows((x, y).into())
                {
                    selected = true;
                    line.push_str(symbol);
                }
                x = x.saturating_add(width);
            }
            if selected {
                lines.push(line.trim_end().to_owned());
            }
        }
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_visible_lines_in_both_directions_and_preserves_wide_symbols() {
        let mut buffer = Buffer::empty(ratatui::layout::Rect::new(0, 0, 8, 2));
        buffer.set_string(0, 0, "AＡB", ratatui::style::Style::default());
        buffer.set_string(0, 1, "hello", ratatui::style::Style::default());
        let mut selection = Selection::default();
        selection.capture(&buffer, vec![buffer.area]);
        selection.start((4, 1).into());
        selection.drag((1, 0).into());
        assert_eq!(selection.finish((1, 0).into()).unwrap(), "ＡB\nhello");
        selection.start((0, 0).into());
        assert!(selection.finish((0, 0).into()).is_none());
    }
}
