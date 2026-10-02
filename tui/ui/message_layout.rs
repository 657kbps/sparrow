//! Cached visual rows, so scrolling never reflows or skips the message prefix.
//!
//! Ratatui does not expose its word wrapper. The untrimmed wrapping rules below
//! are adapted from ratatui-widgets 0.3.2 (src/reflow.rs), with parity tests against
//! Paragraph. Reuse Ratatui's grapheme segmentation, cell widths and styles.
//!
//! The MIT License (MIT)
//! Copyright (c) 2016-2022 Florian Dehau
//! Copyright (c) 2023-2025 The Ratatui Developers
//!
//! Permission is hereby granted, free of charge, to any person obtaining a copy
//! of this software and associated documentation files (the "Software"), to deal
//! in the Software without restriction, including without limitation the rights
//! to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
//! copies of the Software, and to permit persons to whom the Software is
//! furnished to do so, subject to the following conditions:
//!
//! The above copyright notice and this permission notice shall be included in all
//! copies or substantial portions of the Software.
//!
//! THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
//! IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
//! FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
//! AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
//! LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
//! OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
//! SOFTWARE.

use ratatui::{
    buffer::{Buffer, CellWidth},
    layout::{Alignment, Position, Rect},
    style::Style,
    text::{Line, Span, StyledGrapheme, Text},
    widgets::Widget,
};
use std::collections::VecDeque;

#[derive(Default)]
pub(super) struct MessageLayout {
    pub lines: Vec<Line<'static>>,
    pub total: usize,
}

impl MessageLayout {
    /// Count every row, but retain only displayable rows for capped tool output.
    pub fn new(text: Text<'static>, width: u16, cap: Option<usize>) -> Self {
        let mut layout = Self::default();
        for line in &text.lines {
            let alignment = line.alignment.or(text.alignment).unwrap_or(Alignment::Left);
            let style = text.style.patch(line.style);
            wrap_line(line, text.style, width.max(1), |graphemes| {
                layout.total += 1;
                if cap.is_some_and(|cap| layout.lines.len() >= cap) {
                    return;
                }
                let mut spans: Vec<Span<'static>> = Vec::new();
                for grapheme in graphemes {
                    if let Some(last) = spans.last_mut()
                        && last.style == grapheme.style
                    {
                        last.content.to_mut().push_str(grapheme.symbol);
                    } else {
                        spans.push(Span::styled(grapheme.symbol.to_owned(), grapheme.style));
                    }
                }
                layout
                    .lines
                    .push(Line::from(spans).style(style).alignment(alignment));
            });
        }
        if layout.total == 0 {
            layout.total = 1;
            if cap != Some(0) {
                layout.lines.push(Line::default());
            }
        }
        layout
    }
}

/// Draw an already wrapped row by reference, without cloning or reflowing it.
/// Like Paragraph, wide glyphs may cross the row edge, but never the buffer edge.
pub(super) struct MessageRow<'a> {
    pub line: &'a Line<'static>,
    pub style: Style,
}

impl Widget for MessageRow<'_> {
    fn render(self, area: Rect, buffer: &mut Buffer) {
        let area = area.intersection(buffer.area);
        if area.is_empty() {
            return;
        }
        buffer.set_style(area, self.style);
        let width = self
            .line
            .styled_graphemes(Style::default())
            .map(|grapheme| grapheme.symbol.cell_width())
            .sum::<u16>();
        let mut x = match self.line.alignment.unwrap_or(Alignment::Left) {
            Alignment::Left => 0,
            Alignment::Center => (area.width / 2).saturating_sub(width / 2),
            Alignment::Right => area.width.saturating_sub(width),
        };
        for grapheme in self.line.styled_graphemes(Style::default()) {
            let width = grapheme.symbol.cell_width();
            if width == 0 {
                continue;
            }
            let position = Position::new(area.x.saturating_add(x), area.y);
            if !buffer.area.contains(position) {
                break;
            }
            buffer[position]
                .set_symbol(grapheme.symbol)
                .set_style(grapheme.style);
            x = x.saturating_add(width);
        }
    }
}

/// Match Paragraph's Wrap { trim: false }, emitting each row without a full
/// message-sized grapheme buffer. Pending storage is limited to one word/row.
fn wrap_line<'a>(
    line: &'a Line<'_>,
    style: Style,
    width: u16,
    mut emit: impl FnMut(&[StyledGrapheme<'a>]),
) {
    let mut row = Vec::new();
    let mut word = Vec::new();
    let mut whitespace = VecDeque::new();
    let (mut row_width, mut word_width, mut whitespace_width) = (0, 0, 0);
    let mut non_whitespace_previous = false;
    let mut emitted = false;

    for grapheme in line.styled_graphemes(style) {
        let is_whitespace = grapheme.is_whitespace();
        let symbol_width = grapheme.symbol.cell_width();
        if symbol_width > width {
            continue;
        }
        let word_found = non_whitespace_previous && is_whitespace;
        let overflow = row.is_empty() && word_width + whitespace_width + symbol_width > width;
        if word_found || overflow {
            row.extend(whitespace.drain(..));
            row_width += whitespace_width;
            row.append(&mut word);
            row_width += word_width;
            whitespace_width = 0;
            word_width = 0;
        }
        let line_full = row_width >= width;
        let word_overflow = symbol_width > 0 && row_width + whitespace_width + word_width >= width;
        if line_full || word_overflow {
            let mut remaining = width.saturating_sub(row_width);
            emit(&row);
            emitted = true;
            row.clear();
            row_width = 0;
            while let Some(space) = whitespace.front() {
                let space_width = space.symbol.cell_width();
                if space_width > remaining {
                    break;
                }
                whitespace_width -= space_width;
                remaining -= space_width;
                whitespace.pop_front();
            }
            if is_whitespace && whitespace.is_empty() {
                continue;
            }
        }
        if is_whitespace {
            whitespace_width += symbol_width;
            whitespace.push_back(grapheme);
        } else {
            word_width += symbol_width;
            word.push(grapheme);
        }
        non_whitespace_previous = !is_whitespace;
    }
    row.extend(whitespace);
    row.append(&mut word);
    if !row.is_empty() || !emitted {
        emit(&row);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{
        buffer::Buffer,
        layout::Rect,
        style::Color,
        widgets::{Paragraph, Widget, Wrap},
    };

    fn assert_parity(text: Text<'static>, width: u16) {
        let reference = Paragraph::new(text.clone()).wrap(Wrap { trim: false });
        let layout = MessageLayout::new(text, width, None);
        assert_eq!(layout.total, reference.line_count(width).max(1));
        let area = Rect::new(0, 0, width, layout.total as u16);
        // Ratatui can write a wide glyph beyond the requested row in narrow
        // layouts; keep a margin to compare the same buffer writes safely.
        let buffer_area = Rect::new(0, 0, width + 4, area.height);
        let mut expected = Buffer::empty(buffer_area);
        let mut actual = Buffer::empty(buffer_area);
        reference.render(area, &mut expected);
        for (index, line) in layout.lines.iter().enumerate() {
            MessageRow {
                line,
                style: Style::default(),
            }
            .render(Rect::new(0, index as u16, width, 1), &mut actual);
        }
        assert_eq!(actual, expected);
    }

    #[test]
    fn cached_rows_match_ratatui_wrapping_unicode_styles_and_alignment() {
        for width in [1, 2, 3, 5, 10, 20, 80] {
            for source in [
                "",
                "\n\n",
                "  ",
                "a b c",
                "hello world",
                "abc   def",
                "   abc  def    ",
                "a\u{a0}b c\u{200b}def",
                "中文ＡＢ hello",
                "cafe\u{301} 👩‍💻 🇨🇳 👍🏽",
                "word ".repeat(100).as_str(),
                "X".repeat(100).as_str(),
            ] {
                assert_parity(Text::from(source.to_owned()), width);
            }
            let text = Text::from(vec![
                Line::from(vec![
                    Span::styled("bold words ", Style::new().fg(Color::Red)),
                    Span::raw("中文 tail"),
                ])
                .alignment(Alignment::Center),
                Line::from("right aligned text").alignment(Alignment::Right),
                Line::from("final").style(Style::new().bg(Color::Blue)),
            ])
            .style(Style::new().fg(Color::Green));
            assert_parity(text, width);
        }
    }

    #[test]
    fn mixed_whitespace_and_wide_glyphs_match_ratatui() {
        let symbols = ["a", "b", " ", "  ", "中", "\u{a0}", "\u{200b}", "e\u{301}"];
        let mut seed = 7_u64;
        for _ in 0..300 {
            let mut source = String::new();
            for _ in 0..40 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                source.push_str(symbols[(seed >> 32) as usize % symbols.len()]);
            }
            for width in [1, 3, 7, 20] {
                assert_parity(Text::from(source.clone()), width);
            }
        }
    }

    #[test]
    #[ignore = "manual scrolling performance measurement"]
    fn measure_cached_scrolling() {
        use std::{hint::black_box, time::Instant};

        let text = Text::from("unchanged message line\n".repeat(30_000));
        let area = Rect::new(0, 0, 76, 18);
        let start = 25_000;
        let reference = Paragraph::new(text.clone())
            .wrap(Wrap { trim: false })
            .scroll((start as u16, 0));
        let layout = MessageLayout::new(text, area.width, None);
        let mut expected = Buffer::empty(area);
        let mut actual = Buffer::empty(area);
        let before = Instant::now();
        for _ in 0..50 {
            (&reference).render(area, &mut expected);
            black_box(&expected);
        }
        let paragraph_time = before.elapsed();
        let before = Instant::now();
        for _ in 0..50 {
            for (row, line) in layout.lines[start..start + usize::from(area.height)]
                .iter()
                .enumerate()
            {
                MessageRow {
                    line,
                    style: Style::default(),
                }
                .render(Rect::new(0, row as u16, area.width, 1), &mut actual);
            }
            black_box(&actual);
        }
        let cached_time = before.elapsed();
        assert_eq!(actual, expected);
        eprintln!("50 draws at row 25000: Paragraph={paragraph_time:?}, cached={cached_time:?}");
    }

    #[test]
    fn capped_layout_counts_but_does_not_store_hidden_rows() {
        let text = Text::from("long output line\n".repeat(10_000));
        let total = Paragraph::new(text.clone())
            .wrap(Wrap { trim: false })
            .line_count(8);
        let layout = MessageLayout::new(text, 8, Some(4));
        assert_eq!(layout.total, total);
        assert_eq!(layout.lines.len(), 4);
        assert!(
            MessageLayout::new(Text::from("hidden"), 8, Some(0))
                .lines
                .is_empty()
        );
    }
}
