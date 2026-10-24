//! Finding the text a message was written in behind the rows it was rendered into.
//!
//! Rendering Markdown hides the markers a line is written with, the terminal width splits
//! the lines the text never split, and a table is drawn as a grid the text holds only as
//! cells. A copy has to give the text itself back (see [`super::selection`]), so every body
//! row is matched onto the text here: a row that cannot be matched is copied as it is shown
//! instead of as it was written.

use super::message_layout::MessageLayout;
use std::{ops::Range, sync::Arc};

/// A block a frame drew: the rows of the card it is drawn in, the rows of its body inside
/// them, and the text the body was rendered from when it has one of its own.
#[derive(Clone)]
pub(super) struct BlockRows {
    /// The screen rows of the block, padding and heading included.
    pub block: Range<u16>,
    /// The screen rows of its body: the rows the text was rendered into. The rows of the
    /// block outside these are the card, never text of their own.
    pub body: Range<u16>,
    /// The body row the first row of `body` is: the viewport may cut the body short.
    pub first: usize,
    /// Inset bodies draw gutters and borders before this column; those are not source text.
    pub content_x: Option<u16>,
    /// The text the body was rendered from, when it has one to copy back.
    pub source: Option<BlockSource>,
}

impl BlockRows {
    /// How the screen row `y` was written, when the row is one of the body's.
    pub fn row(&self, y: u16) -> Option<Row<'_>> {
        let row = y.checked_sub(self.body.start)?;
        self.body.contains(&y).then(|| {
            self.source.as_ref().map_or(Row::Other, |source| {
                source.row(self.first + usize::from(row))
            })
        })
    }
}

/// The blocks a frame drew, in row order.
pub(super) type Blocks = Vec<BlockRows>;

/// The text a block was rendered from, and where each of its rows was written in it.
#[derive(Clone)]
pub(super) struct BlockSource {
    text: Arc<str>,
    /// Where each body row was written in `text`, in order.
    rows: Arc<[Option<Span>]>,
}

/// What a copy does with one body row of a block that kept the text it was written in.
pub(super) enum Row<'a> {
    /// The row opens a line of the text: the line as it was written, and the rows of the
    /// body the line takes.
    Line(&'a str, usize),
    /// The row opens a line of the text that holds nothing: a copy keeps it as an empty
    /// line.
    Blank,
    /// The renderer drew the row on its own: the rule of a table, the border around its
    /// cells. It stands for no characters of the text, so a copy leaves it out.
    Drawn,
    /// The row holds text that could not be matched back to the line it came from, or it
    /// continues a line that opened on a row above: the rows the frame drew are what a
    /// copy keeps.
    Other,
}

impl BlockSource {
    /// Pair the text a message was written in with the body it was rendered into.
    pub fn new(text: Arc<str>, body: &MessageLayout) -> Self {
        let (lines, of_line) = body.logical_lines();
        let spans = spans(&text, &lines);
        let rows = of_line
            .iter()
            .map(|line| spans.get(*line as usize).cloned().flatten())
            .collect::<Vec<_>>();
        Self {
            text,
            rows: rows.into(),
        }
    }

    /// How the body row `row` was written, when it is the row a line opens on.
    ///
    /// Whole lines: the rows show where a line starts and ends only when a selection takes
    /// them all, so a copy takes the lines rather than a part of one. The rows after the
    /// one a line opens on belong to that line (`Other`): they are never copied from the
    /// text on their own.
    pub fn row(&self, row: usize) -> Row<'_> {
        let span = self.rows.get(row).cloned().flatten();
        match span {
            None => Row::Other,
            // A blank line and a row the renderer drew are copied alike whatever the row
            // above them did: neither needs the rows of the line it belongs to.
            Some(Span::Blank) => Row::Blank,
            Some(Span::Drawn) => Row::Drawn,
            Some(Span::Text(range)) => {
                if row > 0 && self.rows[row - 1] == self.rows[row] {
                    return Row::Other;
                }
                let span = Span::Text(range.clone());
                let rows = self.rows[row..]
                    .iter()
                    .take_while(|below| **below == Some(span.clone()))
                    .count();
                let Some(text) = self
                    .text
                    .get(self.line(range))
                    .map(str::trim_end)
                    .filter(|text| !text.is_empty())
                else {
                    return Row::Blank;
                };
                Row::Line(text, rows)
            }
        }
    }

    /// The lines of the text the range looks at, whole: the markers a row does not show
    /// sit at the ends of the line that holds them.
    fn line(&self, span: Range<usize>) -> Range<usize> {
        let start = self.text[..span.start]
            .rfind('\n')
            .map_or(0, |break_at| break_at + 1);
        let end = self.text[span.end..]
            .find('\n')
            .map_or(self.text.len(), |break_at| span.end + break_at);
        start..end
    }
}

/// Where one row of a body was written in the text it came from.
#[derive(Clone, PartialEq)]
enum Span {
    /// The row shows the lines of the text in the range.
    Text(Range<usize>),
    /// The row shows a line of the text that holds nothing.
    Blank,
    /// The renderer drew the row itself: the rule of a table, the border around its cells.
    /// It stands for no characters of the text.
    Drawn,
}

/// Where each rendered line was written in the text it came from, in order.
///
/// The match compares only the characters that are neither Markdown markers nor
/// whitespace: those are the characters a rendered line is sure to show. Everything else
/// may differ, but a line that has to step over anything else to match is not matched at
/// all, and copying it keeps the rows the frame drew.
fn spans(text: &str, lines: &[String]) -> Vec<Option<Span>> {
    let source = line_ranges(text);
    let mut spans = Vec::with_capacity(lines.len());
    let mut cursor = 0;
    let mut index = 0;
    while index < lines.len() {
        let wanted = plain(&lines[index]);
        if wanted.is_empty() {
            // A row with no characters of its own: the space the layout keeps between
            // lines, a table rule, the fence that closes a block. A blank row stands for a
            // line that holds nothing either; a row the renderer drew stands for the line
            // the text writes where it is drawn (the rule of a table, a fence).
            let blank = lines[index].trim().is_empty();
            match source.get(cursor) {
                // A line the text writes with markers alone: the rule of a table, the fence
                // that closes a block. The row was drawn where that line sits, so it stands
                // for the line.
                Some(line) if !line.is_empty() && plain(&text[line.clone()]).is_empty() => {
                    spans.push(Some(Span::Text(line.clone())));
                    cursor += 1;
                }
                // A line that holds nothing, drawn as a blank row.
                Some(line) if blank && plain(&text[line.clone()]).is_empty() => {
                    spans.push(Some(Span::Blank));
                    cursor += 1;
                }
                _ if blank => spans.push(Some(Span::Blank)),
                _ => spans.push(Some(Span::Drawn)),
            }
            index += 1;
            continue;
        }
        // A table row the width split across its columns: the pieces of each cell are
        // gathered from the drawn rows until the row is whole again.
        if let Some((span, next, end)) = table(text, &source, cursor, lines, index) {
            spans.extend((index..end).map(|_| Some(span.clone())));
            cursor = next;
            index = end;
            continue;
        }
        let (found, next) = find(text, &source, cursor, &wanted);
        spans.push(found.map(Span::Text));
        cursor = next;
        index += 1;
    }
    spans
}

/// Lines the renderer draws on its own, between the lines that hold text (the rule of
/// a table, an image, an HTML block), may be stepped over; no more than a few, so a
/// line of the text that happens to read like another one cannot be matched far away.
const STEPPED: usize = 4;

/// The table row the rows `index..` draw, when they draw one: the line of the text it was
/// written as, the line the next row looks at, and the row after the drawn ones.
///
/// A table is drawn as a grid: the borders, the padding and the wrap of a column are not in
/// the text, and one row of the text can take several drawn rows. The cells of a line of
/// the text are matched against the cells the drawn rows show, in order, so the row is
/// found again as the line it was written as.
fn table(
    text: &str,
    source: &[Range<usize>],
    cursor: usize,
    lines: &[String],
    index: usize,
) -> Option<(Span, usize, usize)> {
    drawn(&lines[index])?;
    let mut stepped = 0;
    for start in cursor..source.len() {
        let line = &text[source[start].clone()];
        if let Some(cells) = written(line)
            && let Some(end) = gather(lines, index, cells)
        {
            return Some((Span::Text(source[start].clone()), start + 1, end));
        }
        if !plain(line).is_empty() {
            stepped += 1;
            if stepped > STEPPED {
                break;
            }
        }
    }
    None
}

/// The drawn row the table row takes: the cells of the text are gathered from the drawn
/// rows, in order, until every one of them is whole again.
fn gather(lines: &[String], from: usize, mut cells: Vec<String>) -> Option<usize> {
    let mut index = from;
    while cells.iter().any(|cell| !cell.is_empty()) {
        let pieces = drawn(lines.get(index)?)?;
        if pieces.len() != cells.len() {
            return None;
        }
        for (piece, cell) in pieces.iter().zip(cells.iter_mut()) {
            *cell = cell.strip_prefix(piece.as_str())?.to_owned();
        }
        index += 1;
    }
    Some(index)
}

/// The characters of each cell of a drawn table row, in order.
fn drawn(line: &str) -> Option<Vec<String>> {
    if !line.contains('│') {
        return None;
    }
    let mut cells = line.split('│').map(plain).collect::<Vec<_>>();
    // The border is drawn outside the first and the last cell.
    if cells.first().is_some_and(|cell| cell.is_empty()) {
        cells.remove(0);
    }
    if cells.last().is_some_and(|cell| cell.is_empty()) {
        cells.pop();
    }
    (!cells.is_empty()).then_some(cells)
}

/// The characters of each cell of a line of a table in the text, in order.
fn written(line: &str) -> Option<Vec<String>> {
    let trimmed = line.trim_start();
    if !trimmed.starts_with('|') {
        return None;
    }
    let mut cells = trimmed.split('|').map(plain).collect::<Vec<_>>();
    cells.remove(0);
    if cells.last().is_some_and(|cell| cell.is_empty()) {
        cells.pop();
    }
    (!cells.is_empty()).then_some(cells)
}

/// The lines of the text one rendered line was written as.
///
/// One rendered line can be several lines of the text (a paragraph the author broke by
/// hand), so the lines are gathered until they hold the characters of the rendered one.
fn find(
    text: &str,
    source: &[Range<usize>],
    cursor: usize,
    wanted: &str,
) -> (Option<Range<usize>>, usize) {
    let mut stepped = 0;
    for start in cursor..source.len() {
        let mut gathered = String::new();
        let mut first = None;
        for end in start..source.len() {
            let line = plain(&text[source[end].clone()]);
            // A blank line holds nothing: it can only sit between the lines of a
            // paragraph the author broke, never be one of them.
            if line.is_empty() {
                continue;
            }
            if !wanted.starts_with(&gathered) {
                break;
            }
            first.get_or_insert(end);
            gathered.push_str(&line);
            if gathered == wanted {
                let first = first.expect("a line holds characters");
                return (Some(source[first].start..source[end].end), end + 1);
            }
        }
        if !plain(&text[source[start].clone()]).is_empty() {
            stepped += 1;
            if stepped > STEPPED {
                break;
            }
        }
    }
    (None, cursor)
}

/// The byte range of every line of the text, without its line break.
fn line_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = 0;
    for (index, byte) in text.bytes().enumerate() {
        if byte == b'\n' {
            ranges.push(start..index);
            start = index + 1;
        }
    }
    ranges.push(start..text.len());
    ranges
}

/// The characters of a line that are its text: neither the markers Markdown is written
/// with nor the whitespace the layout adds around them.
fn plain(line: &str) -> String {
    line.chars()
        .filter(|character| !is_marker(*character) && !character.is_whitespace())
        .collect()
}

/// The characters a renderer is free to hide or draw: the text between them is what a
/// copy is after, and whether one is missing (or one too many) says nothing about it.
fn is_marker(character: char) -> bool {
    matches!(
        character,
        '*' | '_'
            | '`'
            | '~'
            | '#'
            | '>'
            | '<'
            | '['
            | ']'
            | '('
            | ')'
            | '!'
            | '|'
            | '-'
            | '+'
            | '='
            | '\\'
    ) || ('\u{2500}'..='\u{257f}').contains(&character)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The spans of the rendered lines of a text, as a copy would ask for them: the text of
    /// a line, an empty string for a line that holds nothing, and `None` for a row the
    /// renderer drew or a row that could not be matched back at all.
    fn rendered(text: &str, lines: &[&str]) -> Vec<Option<String>> {
        let lines = lines
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>();
        spans(text, &lines)
            .into_iter()
            .map(|span| match span {
                Some(Span::Text(span)) => Some(text[span].to_string()),
                Some(Span::Blank) => Some(String::new()),
                Some(Span::Drawn) | None => None,
            })
            .collect()
    }

    #[test]
    fn markers_and_width_both_lead_back_to_the_line_they_hid() {
        let text = "# Title\n\nA **bold** claim with a [link](https://example.com).";
        assert_eq!(
            rendered(
                text,
                &[
                    "Title",
                    "",
                    "A bold claim with a link (https://example.com)."
                ]
            ),
            [
                Some("# Title".to_string()),
                Some(String::new()),
                Some("A **bold** claim with a [link](https://example.com).".to_string()),
            ]
        );
        // A quote and its list keep the markers they are drawn with.
        let text = "> quoted\n\n- one\n- two";
        assert_eq!(
            rendered(text, &["> quoted", "", "- one", "- two"]),
            [
                Some("> quoted".to_string()),
                Some(String::new()),
                Some("- one".to_string()),
                Some("- two".to_string()),
            ]
        );
    }

    #[test]
    fn a_paragraph_the_author_broke_by_hand_is_one_rendered_line() {
        let text = "A paragraph\nbroken by hand\nin three lines.";
        assert_eq!(
            rendered(text, &["A paragraph broken by hand in three lines."]),
            [Some(text.to_string())]
        );
    }

    #[test]
    fn code_and_tables_keep_their_own_lines() {
        let text = "```rust\nfn main() {}\n```";
        assert_eq!(
            rendered(text, &["```rust", "fn main() {}", "```"]),
            [
                Some("```rust".to_string()),
                Some("fn main() {}".to_string()),
                Some("```".to_string()),
            ]
        );
        // A table is drawn with borders the text does not have, and the rule between its
        // header and its rows is drawn where the text holds the dashes of the rule: the
        // rows the renderer drew stand for no text, the ones that hold cells lead back.
        let text = "| a | b |\n| - | - |\n| 1 | 2 |";
        assert_eq!(
            rendered(
                text,
                &[
                    "┌───┬───┐",
                    "│ a │ b │",
                    "├───┼───┤",
                    "│ 1 │ 2 │",
                    "└───┴───┘"
                ]
            ),
            [
                None,
                Some("| a | b |".to_string()),
                Some("| - | - |".to_string()),
                Some("| 1 | 2 |".to_string()),
                None,
            ]
        );
    }

    #[test]
    fn a_table_row_the_width_wrapped_leads_back_to_its_own_line() {
        // The width wraps a cell: the row of the text is drawn on two rows, and the pieces
        // of the cells come from both of them.
        let text = "| one | two |\n| - | - |\n| a cell long enough to wrap | a second one |";
        assert_eq!(
            rendered(
                text,
                &[
                    "┌──────┬──────┐",
                    "│ one  │ two  │",
                    "├──────┼──────┤",
                    "│ acel │ asec │",
                    "│ llong│ ondo │",
                    "│ enoughtowrap│ ne │",
                    "└──────┴──────┘",
                ]
            ),
            [
                None,
                Some("| one | two |".to_string()),
                Some("| - | - |".to_string()),
                Some(text.lines().nth(2).unwrap().to_string()),
                Some(text.lines().nth(2).unwrap().to_string()),
                Some(text.lines().nth(2).unwrap().to_string()),
                None,
            ]
        );
    }

    #[test]
    fn a_line_that_cannot_be_matched_back_says_so() {
        // The rows show text the line does not hold: a range elided by the renderer.
        let text = "the whole line stays as it was written";
        assert_eq!(
            rendered(text, &["the whole line…"]),
            [None],
            "a copy keeps the rows when the text behind them cannot be found"
        );
        assert_eq!(rendered(text, &["not in the text at all"]), [None]);
    }
}
