//! Shared candidate-menu chrome and row styles. Callers own their entries,
//! selection, scrolling and text layout; this keeps unrelated pickers consistent.
use super::{HORIZONTAL_PADDING, theme::Theme};
use ratatui::{
    Frame,
    layout::{Margin, Rect},
    style::{Modifier, Style},
    widgets::{Block, Clear, Paragraph},
};

pub(super) struct CandidateMenu {
    /// Visible entry rows, excluding the top half-block edge. Also suitable for hit testing.
    pub rows: Rect,
}

/// A candidate menu shows at most this many entry rows; scrolling reveals the rest.
pub const MAX_ROWS: usize = 10;

pub(super) struct CandidateRow {
    pub content: Rect,
    pub primary: Style,
    pub secondary: Style,
}

impl CandidateMenu {
    /// Preferred height including the edge, showing at most [`MAX_ROWS`]
    /// entries. A one-row viewport drops the edge rather than hiding its only
    /// entry; an empty menu reserves no space.
    pub fn height(entries: usize) -> u16 {
        if entries == 0 {
            0
        } else {
            entries.min(MAX_ROWS).saturating_add(1) as u16
        }
    }

    pub fn draw(frame: &mut Frame, area: Rect) -> Self {
        let edge = u16::from(area.height > 1);
        let rows = Rect::new(
            area.x,
            area.y + edge,
            area.width,
            area.height.saturating_sub(edge),
        );
        if !area.is_empty() {
            frame.render_widget(Clear, area);
            frame.render_widget(Block::default().style(Theme::panel()), area);
            if edge > 0 {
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
        }
        Self { rows }
    }

    /// Paint a full-width selection band, including the horizontal padding.
    /// Primary labels become bold on selection; secondary text inherits the
    /// same dark foreground instead of retaining its unselected muted color.
    pub fn row(&self, frame: &mut Frame, offset: usize, selected: bool) -> Option<CandidateRow> {
        if self.rows.is_empty() || offset >= usize::from(self.rows.height) {
            return None;
        }
        let row = Rect::new(self.rows.x, self.rows.y + offset as u16, self.rows.width, 1);
        let style = if selected {
            Theme::selected()
        } else {
            Theme::panel()
        };
        frame.render_widget(Block::default().style(style), row);
        Some(CandidateRow {
            content: row.inner(Margin::new(HORIZONTAL_PADDING, 0)),
            primary: if selected {
                style.add_modifier(Modifier::BOLD)
            } else {
                style
            },
            secondary: if selected { style } else { Theme::muted() },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn menu_edge_and_selection_band_fill_the_width_at_nonzero_origins() {
        let mut terminal = Terminal::new(TestBackend::new(16, 8)).unwrap();
        terminal
            .draw(|frame| {
                let menu = CandidateMenu::draw(frame, Rect::new(2, 1, 12, 4));
                assert_eq!(menu.rows, Rect::new(2, 2, 12, 3));
                let selected = menu.row(frame, 1, true).unwrap();
                assert_eq!(selected.content, Rect::new(4, 3, 8, 1));
                assert_eq!(
                    selected.primary,
                    Theme::selected().add_modifier(Modifier::BOLD)
                );
                assert_eq!(selected.secondary, Theme::selected());
                let normal = menu.row(frame, 0, false).unwrap();
                assert_eq!(normal.primary, Theme::panel());
                assert_eq!(normal.secondary, Theme::muted());
                assert!(menu.row(frame, 3, true).is_none());
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        for x in 2..14 {
            assert_eq!(buffer[(x, 1)].symbol(), "▄");
            assert_eq!(buffer[(x, 1)].fg, Theme::panel().bg.unwrap());
            assert_eq!(buffer[(x, 1)].bg, Theme::text().bg.unwrap());
            assert_eq!(buffer[(x, 2)].bg, Theme::panel().bg.unwrap());
            assert_eq!(buffer[(x, 3)].bg, Theme::selected().bg.unwrap());
            assert_eq!(buffer[(x, 3)].fg, Theme::selected().fg.unwrap());
        }
    }

    #[test]
    fn empty_and_tiny_menus_keep_rows_and_padding_safe() {
        assert_eq!(CandidateMenu::height(0), 0);
        assert_eq!(CandidateMenu::height(1), 2);
        assert_eq!(CandidateMenu::height(10), 11);
        assert_eq!(CandidateMenu::height(11), 11);
        assert_eq!(CandidateMenu::height(usize::MAX), 11);
        let mut terminal = Terminal::new(TestBackend::new(4, 4)).unwrap();
        for width in 0..=4 {
            for height in 0..=4 {
                terminal
                    .draw(|frame| {
                        let area = Rect::new(0, 0, width, height);
                        let menu = CandidateMenu::draw(frame, area);
                        assert_eq!(
                            menu.rows.height,
                            height.saturating_sub(u16::from(height > 1))
                        );
                        let row = menu.row(frame, 0, true);
                        if area.is_empty() {
                            assert!(row.is_none());
                        } else {
                            assert!(row.unwrap().content.width <= width);
                        }
                    })
                    .unwrap();
            }
        }
    }
}
