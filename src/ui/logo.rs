use super::{
    HORIZONTAL_PADDING,
    theme::{Role, Theme},
};
use ratatui::{
    Frame,
    layout::{Margin, Rect},
    style::{Color, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

/// The Sparrow wordmark: `F` is a solid unit, `I` the shadow it casts one unit below and ` `
/// stays empty.
///
/// The design grid doubles every column so that each unit is square on screen: a unit is two
/// cells wide and one cell tall. The doubling is exact and two design rows share one cell, so
/// the wordmark packs into half block cells without losing a single edge.
///
/// The light comes from straight above: every solid unit dims the unit directly below it, so
/// all stroke undersides are shadowed — inside a letter as much as under the baseline and
/// under the descender — and a shadow is never more than that single unit tall.
const MATRIX: [&str; 8] = [
    "FFFFFFFF    FFFFFFFF    FFFFFFFF    FFFFFF    FFFFFF    FFFFFFFF    FF  FF  FF",
    "FFIIIIII    FFIIIIFF    IIIIIIFF    FFIIII    FFIIII    FFIIIIFF    FF  FF  FF",
    "FFFFFFFF    FF    FF    FFFFFFFF    FF        FF        FF    FF    FF  FF  FF",
    "IIIIIIFF    FF    FF    FFIIIIFF    FF        FF        FF    FF    FF  FF  FF",
    "FFFFFFFF    FFFFFFFF    FFFFFFFF    FF        FF        FFFFFFFF    FFFFIIFFFF",
    "IIIIIIII    FFIIIIII    IIIIIIII    II        II        IIIIIIII    IIII  IIII",
    "            FF                                                                ",
    "            II                                                                ",
];

/// Columns and rows of the drawn wordmark: one half block cell per design unit.
const WIDTH: u16 = (MATRIX[0].len() / 2) as u16;
const ROWS: usize = MATRIX.len().div_ceil(2);

/// Half blocks paint one color per half cell, so two design rows fit in one cell.
const UPPER: char = '▀';
const LOWER: char = '▄';
/// Both halves share one color, which a single full block paints without the background.
const FULL: char = '█';

/// Empty row between the top of the terminal and the wordmark.
const TOP_PADDING: u16 = 1;

/// Rows the band above the transcript occupies: the empty row above the wordmark, the wordmark
/// itself and the empty row that separates it from the transcript.
pub(super) const HEIGHT: u16 = TOP_PADDING + ROWS as u16 + 1;

/// Rows reserved above the transcript, or zero when the wordmark is hidden or cannot fit.
///
/// A terminal too narrow for the whole wordmark keeps the transcript instead of a cut-off
/// logo, and the transcript always keeps at least one row for its own content.
pub(super) fn height(visible: bool, width: u16, rows: u16) -> u16 {
    let fits = width >= WIDTH + HORIZONTAL_PADDING * 2 && rows > HEIGHT;
    if visible && fits { HEIGHT } else { 0 }
}

/// Draw the wordmark across `area`.
pub(super) fn draw(frame: &mut Frame, area: Rect) {
    let lines: Vec<Line<'static>> = (0..ROWS)
        .map(|index| line(MATRIX[index * 2], MATRIX.get(index * 2 + 1).copied()))
        .collect();
    // The band keeps an empty row above the wordmark, clear of the top of the terminal.
    let area = Rect::new(
        area.x,
        area.y.saturating_add(TOP_PADDING),
        area.width,
        area.height.saturating_sub(TOP_PADDING),
    );
    frame.render_widget(
        Paragraph::new(lines).style(Theme::text()),
        area.inner(Margin::new(HORIZONTAL_PADDING, 0)),
    );
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Shade {
    #[default]
    Solid,
    Shadow,
}

impl Shade {
    /// The two shades the interface already uses: the terminal foreground for the letters and
    /// the deeper of its dim steps for the shadow, the same recipe as the path row. The
    /// wordmark adds no color of its own.
    fn color(self) -> Color {
        let role = match self {
            Self::Solid => Role::Surface,
            Self::Shadow => Role::Path,
        };
        Theme::style(role).fg.unwrap_or(Color::Reset)
    }
}

/// Shade of one half of a design unit; `None` is the empty half of the design grid.
fn shade(cell: char) -> Option<Shade> {
    match cell {
        'F' => Some(Shade::Solid),
        'I' => Some(Shade::Shadow),
        _ => None,
    }
}

type Halves = (Option<Shade>, Option<Shade>);

/// Glyph and colors of one cell.
///
/// An empty half keeps the surface background, and the solid shade is the terminal foreground,
/// which only the ink channel can paint: a cell whose halves share a shade is a full block, and
/// when they differ the glyph inks the solid one.
fn cell(halves: Halves) -> (char, Style) {
    let surface = Theme::text().bg.unwrap_or(Color::Reset);
    let color = |shade: Shade| shade.color();
    let solid = Shade::Solid.color();
    let style = |fg: Color, bg: Color| Style::default().fg(fg).bg(bg);
    match halves {
        (None, None) => (' ', style(surface, surface)),
        (Some(top), None) => (UPPER, style(color(top), surface)),
        (None, Some(bottom)) => (LOWER, style(color(bottom), surface)),
        (Some(top), Some(bottom)) if top == bottom => (FULL, style(color(top), surface)),
        (Some(Shade::Solid), Some(bottom)) => (UPPER, style(solid, color(bottom))),
        (Some(top), Some(_)) => (LOWER, style(solid, color(top))),
    }
}

/// One drawn row: `top` and `bottom` are the two design rows packed into its two halves.
fn line(top: &str, bottom: Option<&str>) -> Line<'static> {
    let upper: String = top.chars().step_by(2).collect();
    let lower: String = match bottom {
        Some(row) => row.chars().step_by(2).collect(),
        None => " ".repeat(upper.chars().count()),
    };
    let mut spans = Vec::new();
    let mut run = String::new();
    let mut halves = (None, None);
    for (top, bottom) in upper.chars().zip(lower.chars()) {
        let next = (shade(top), shade(bottom));
        if next != halves {
            flush(&mut spans, &mut run, halves);
            halves = next;
        }
        run.push(cell(next).0);
    }
    flush(&mut spans, &mut run, halves);
    Line::from(spans)
}

fn flush(spans: &mut Vec<Span<'static>>, run: &mut String, halves: Halves) {
    if run.is_empty() {
        return;
    }
    spans.push(Span::styled(std::mem::take(run), cell(halves).1));
}

#[cfg(test)]
#[path = "logo_test.rs"]
mod tests;
