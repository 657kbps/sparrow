//! Cached visual rows, so scrolling never reflows or skips the message prefix.
//!
//! Ratatui does not expose its word wrapper. The untrimmed wrapping rules below
//! are adapted from ratatui-widgets 0.3.2 (src/reflow.rs), with parity tests against
//! Paragraph for the whitespace handling. On top of that, CJK text gets break
//! opportunities between characters with basic kinsoku rules, so Chinese and
//! Japanese fill each row like a CJK typesetter instead of moving a whole
//! sentence to the next row. Latin words, identifiers and URLs stay whole.
//! Reuse Ratatui's grapheme segmentation, cell widths and styles.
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

/// How a rendered row continues the row above it, so the rows can be joined back
/// into the text they came from.
///
/// Wrapping is an artefact of the terminal width: a logical line wider than the row
/// is drawn on several rows. Copying the screen verbatim would insert line breaks
/// and leading whitespace that the text never had.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum Join {
    /// A new logical line: the rows are joined with a newline.
    #[default]
    Hard,
    /// A soft wrap that dropped the whitespace separating two words: the rows are
    /// joined with a single space.
    Space,
    /// A soft wrap between characters that need no separator (CJK breaks): the rows
    /// are joined directly.
    Glue,
}

#[derive(Default)]
pub(super) struct MessageLayout {
    pub lines: Vec<Line<'static>>,
    /// How each row continues the row above it, aligned with `lines`. The first row
    /// is always [`Join::Hard`].
    pub joins: Vec<Join>,
}

/// The rows one frame drew as a continuation of the row above them: the screen row,
/// and how it joins that row. The clipboard turns them back into logical lines.
pub(super) type Wraps = Vec<(u16, Join)>;

impl MessageLayout {
    /// Wrap text into the visual rows it occupies at the given width.
    pub fn new(text: Text<'static>, width: u16) -> Self {
        Self::joined(text, width, &[])
    }

    /// Wrap text whose lines already say how they continue the line above them.
    ///
    /// Pre-wrapped rows (the indented continuations of a Markdown list item) arrive
    /// as separate lines and keep the join the wrapper computed for them, so the
    /// copy sees one logical line instead of the indented rows.
    pub fn joined(text: Text<'static>, width: u16, joins: &[Join]) -> Self {
        let mut layout = Self::default();
        for (index, line) in text.lines.iter().enumerate() {
            let alignment = line.alignment.or(text.alignment).unwrap_or(Alignment::Left);
            let style = text.style.patch(line.style);
            let join = joins.get(index).copied().unwrap_or(Join::Hard);
            wrap_line(line, text.style, width.max(1), join, |graphemes, join| {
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
                layout.joins.push(join);
            });
        }
        if layout.lines.is_empty() {
            layout.lines.push(Line::default());
            layout.joins.push(Join::Hard);
        }
        layout
    }

    /// The lines the body was built from, in order, and the line each row belongs to.
    ///
    /// A line wider than the width fills several rows; they are joined back here the
    /// way a copy joins them, so the text is what the rows stand for.
    pub fn logical_lines(&self) -> (Vec<String>, Vec<u32>) {
        let mut lines: Vec<String> = Vec::with_capacity(self.lines.len());
        let mut rows: Vec<u32> = Vec::with_capacity(self.lines.len());
        for (index, row) in self.lines.iter().enumerate() {
            let text = row.to_string();
            if self.join(index) == Join::Hard || lines.is_empty() {
                lines.push(text);
            } else {
                let line = lines.last_mut().expect("a line was just pushed");
                if self.join(index) == Join::Space && !line.is_empty() {
                    line.push(' ');
                }
                line.push_str(&text);
            }
            rows.push((lines.len() - 1) as u32);
        }
        (lines, rows)
    }

    /// How the row at `index` continues the row above it.
    pub fn join(&self, index: usize) -> Join {
        self.joins[index]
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
/// Between graphemes, CJK break opportunities end the pending word.
///
/// Each row is emitted with the [`Join`] that binds it to the row above: `join` for
/// the first row of the logical line, then whatever the wrap dropped at the boundary.
fn wrap_line<'a>(
    line: &'a Line<'_>,
    style: Style,
    width: u16,
    join: Join,
    mut emit: impl FnMut(&[StyledGrapheme<'a>], Join),
) {
    let mut wrapper = Wrapper::new(width, join);
    let mut previous: Option<(char, bool)> = None;
    for grapheme in line.styled_graphemes(style) {
        let whitespace = grapheme.is_whitespace();
        if let Some((previous, false)) = previous
            && !whitespace
            && let Some(current) = grapheme.symbol.chars().next()
            && allows_break(previous, current)
        {
            wrapper.break_at(&mut emit);
        }
        previous = grapheme.symbol.chars().next_back().map(|c| (c, whitespace));
        wrapper.push(grapheme, &mut emit);
    }
    wrapper.finish(&mut emit);
}

/// One line being wrapped. The ratatui state machine is kept intact; only
/// [`Wrapper::break_at`] adds CJK break opportunities.
struct Wrapper<'a> {
    width: u16,
    row: Vec<StyledGrapheme<'a>>,
    word: Vec<StyledGrapheme<'a>>,
    whitespace: VecDeque<StyledGrapheme<'a>>,
    row_width: u16,
    word_width: u16,
    whitespace_width: u16,
    non_whitespace_previous: bool,
    /// The pending word contains a CJK grapheme, so CJK rules may split it.
    word_cjk: bool,
    emitted: bool,
    /// How the row about to be emitted continues the row above it. Set from the
    /// logical line's join for its first row, then from what each wrap drops.
    pending: Join,
}

impl<'a> Wrapper<'a> {
    fn new(width: u16, join: Join) -> Self {
        Self {
            width,
            row: Vec::new(),
            word: Vec::new(),
            whitespace: VecDeque::new(),
            row_width: 0,
            word_width: 0,
            whitespace_width: 0,
            non_whitespace_previous: false,
            word_cjk: false,
            emitted: false,
            pending: join,
        }
    }

    /// Append the finished pending word to the row (ratatui's `word_found` step).
    fn commit(&mut self) {
        self.row.extend(self.whitespace.drain(..));
        self.row_width += self.whitespace_width;
        self.row.append(&mut self.word);
        self.row_width += self.word_width;
        self.whitespace_width = 0;
        self.word_width = 0;
        self.word_cjk = false;
    }

    /// Emit the pending row, dropping whitespace that fitted in it (ratatui's
    /// `line_full`/`word_overflow` step). Dropped whitespace is the separator the
    /// wrap removed, so the next row is joined back with a space.
    fn flush(&mut self, emit: &mut impl FnMut(&[StyledGrapheme<'a>], Join)) {
        let mut remaining = self.width.saturating_sub(self.row_width);
        let join = std::mem::replace(&mut self.pending, Join::Glue);
        emit(&self.row, join);
        self.emitted = true;
        self.row.clear();
        self.row_width = 0;
        while let Some(space) = self.whitespace.front() {
            let space_width = space.symbol.cell_width();
            if space_width > remaining {
                break;
            }
            self.whitespace_width -= space_width;
            remaining -= space_width;
            self.whitespace.pop_front();
            self.pending = Join::Space;
        }
    }

    fn push(
        &mut self,
        grapheme: StyledGrapheme<'a>,
        emit: &mut impl FnMut(&[StyledGrapheme<'a>], Join),
    ) {
        let is_whitespace = grapheme.is_whitespace();
        let symbol_width = grapheme.symbol.cell_width();
        if symbol_width > self.width {
            return;
        }
        let word_found = self.non_whitespace_previous && is_whitespace;
        let overflow = self.row.is_empty()
            && self.word_width + self.whitespace_width + symbol_width > self.width;
        if word_found || overflow {
            // A real whitespace flushes the word without checking it against
            // the row; for CJK words that would let a wide glyph cross the
            // edge, so end the row before committing them.
            if word_found
                && self.word_cjk
                && !self.row.is_empty()
                && self.row_width + self.whitespace_width + self.word_width > self.width
            {
                self.flush(emit);
            }
            self.commit();
        }
        let line_full = self.row_width >= self.width;
        let word_overflow = symbol_width > 0
            && self.row_width + self.whitespace_width + self.word_width >= self.width;
        if line_full || word_overflow {
            self.flush(emit);
            if is_whitespace && self.whitespace.is_empty() {
                // The row is full: this whitespace is the separator the wrap drops.
                self.pending = Join::Space;
                return;
            }
            // The row was flushed while a word was still growing. Mixed-width
            // words can already exceed an empty row by now, so emit the word
            // first instead of letting it overflow the row it is appended to.
            if !self.word.is_empty()
                && (self.word_cjk || grapheme_cjk(&grapheme))
                && self.word_width + self.whitespace_width + symbol_width > self.width
            {
                self.commit();
                self.flush(emit);
            }
        }
        if is_whitespace {
            self.whitespace_width += symbol_width;
            self.whitespace.push_back(grapheme);
        } else {
            self.word_width += symbol_width;
            self.word_cjk |= grapheme_cjk(&grapheme);
            self.word.push(grapheme);
        }
        self.non_whitespace_previous = !is_whitespace;
    }

    /// A CJK break opportunity ends the pending word. A real whitespace reaches
    /// `commit` through `word_found`, which does not check the width of a
    /// one-grapheme word; doing that here keeps wide CJK glyphs inside the row.
    fn break_at(&mut self, emit: &mut impl FnMut(&[StyledGrapheme<'a>], Join)) {
        if self.word.is_empty() {
            return;
        }
        if !self.row.is_empty()
            && self.row_width + self.whitespace_width + self.word_width > self.width
        {
            self.flush(emit);
        }
        self.commit();
        if self.row_width >= self.width {
            self.flush(emit);
        }
    }

    fn finish(mut self, emit: &mut impl FnMut(&[StyledGrapheme<'a>], Join)) {
        // The tail word is appended without another fit check in ratatui. For a
        // CJK word that would let the last wide glyph cross the row edge, so
        // emit the row first and give the word its own row (it always fits one).
        if self.word_cjk && self.row_width + self.whitespace_width + self.word_width > self.width {
            if !self.row.is_empty() {
                self.flush(emit);
            }
            self.commit();
            if !self.row.is_empty() {
                emit(&self.row, self.pending);
            }
            return;
        }
        self.row.extend(self.whitespace);
        self.row.append(&mut self.word);
        if !self.row.is_empty() || !self.emitted {
            emit(&self.row, self.pending);
        }
    }
}

/// Whether a grapheme takes part in CJK line breaking (and may need the
/// wide-glyph fit checks added on top of ratatui's whitespace handling).
fn grapheme_cjk(grapheme: &StyledGrapheme<'_>) -> bool {
    grapheme
        .symbol
        .chars()
        .any(|character| break_class(character) != BreakClass::Glue)
}

/// Line-breaking class for CJK-aware wrapping. The sets follow the spirit of
/// UAX #14, limited to the rules that matter for mixed CJK text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BreakClass {
    /// Letters, digits, ASCII punctuation and everything else: adjacent glue
    /// stays together so words, identifiers and URLs remain whole.
    Glue,
    /// Opening brackets and quotes: a line must not end with one of these.
    Open,
    /// Closing brackets and quotes: a line must not start with one of these.
    /// Non-East-Asian forms attach to a following word character (UAX #14 LB30).
    CloseBracket,
    /// Closing punctuation and nonstarters: a line must not start with one of
    /// these, but may end with one.
    Close,
    /// Ideographs, kana, Hangul and fullwidth forms: breakable on both sides.
    Cjk,
}

fn break_class(character: char) -> BreakClass {
    match character {
        '（' | '【' | '《' | '「' | '『' | '〈' | '〔' | '〖' | '〘' | '〚' | '［' | '｛'
        | '｟' | '｢' | '“' | '‘' | '«' | '‹' | '(' | '[' | '{' => BreakClass::Open,
        '）' | '】' | '》' | '」' | '』' | '〉' | '〕' | '〗' | '〙' | '〛' | '］' | '｝'
        | '｠' | '｣' | '”' | '’' | '»' | '›' | ')' | ']' | '}' => {
            BreakClass::CloseBracket
        }
        '、' | '。' | '，' | '．' | '：' | '；' | '！' | '？' | '％' | '…' | '‥' | '·' | '・'
        | '｡' | '､' | '･' | 'ー' | '々' | '〻' | 'ゝ' | 'ゞ' | 'ヽ' | 'ヾ' | 'ｰ' | 'ﾞ' | 'ﾟ'
        | '—' | '–' | '～' | '〜' | '〰' => BreakClass::Close,
        _ if is_small_kana(character) => BreakClass::Close,
        _ if is_cjk_character(character) => BreakClass::Cjk,
        _ => BreakClass::Glue,
    }
}

/// Small kana and phonetic extensions attach to the character before them.
fn is_small_kana(character: char) -> bool {
    matches!(
        character,
        '\u{3041}' | '\u{3043}' | '\u{3045}' | '\u{3047}' | '\u{3049}' | '\u{3063}'
            | '\u{3083}' | '\u{3085}' | '\u{3087}' | '\u{308E}' | '\u{3095}' | '\u{3096}'
            | '\u{30A1}' | '\u{30A3}' | '\u{30A5}' | '\u{30A7}' | '\u{30A9}' | '\u{30C3}'
            | '\u{30E3}' | '\u{30E5}' | '\u{30E7}' | '\u{30EE}' | '\u{30F5}' | '\u{30F6}'
            | '\u{31F0}'..='\u{31FF}'
            | '\u{FF67}'..='\u{FF6F}'
    )
}

/// CJK scripts and symbols, including fullwidth and compatibility forms.
fn is_cjk_character(character: char) -> bool {
    matches!(
        character,
        '\u{2E80}'..='\u{2EFF}'   // CJK radicals supplement
            | '\u{2F00}'..='\u{2FDF}'   // Kangxi radicals
            | '\u{3000}'..='\u{303F}'   // CJK symbols and punctuation
            | '\u{3040}'..='\u{309F}'   // Hiragana
            | '\u{30A0}'..='\u{30FF}'   // Katakana
            | '\u{3100}'..='\u{312F}'   // Bopomofo
            | '\u{3130}'..='\u{318F}'   // Hangul compatibility jamo
            | '\u{3190}'..='\u{319F}'   // Kanbun
            | '\u{31A0}'..='\u{31BF}'   // Bopomofo extended
            | '\u{31C0}'..='\u{31EF}'   // CJK strokes
            | '\u{31F0}'..='\u{31FF}'   // Katakana phonetic extensions
            | '\u{3200}'..='\u{32FF}'   // Enclosed CJK letters and months
            | '\u{3300}'..='\u{33FF}'   // CJK compatibility
            | '\u{3400}'..='\u{4DBF}'   // Unified ideographs extension A
            | '\u{4E00}'..='\u{9FFF}'   // Unified ideographs
            | '\u{A960}'..='\u{A97F}'   // Hangul jamo extended-A
            | '\u{AC00}'..='\u{D7AF}'   // Hangul syllables
            | '\u{D7B0}'..='\u{D7FF}'   // Hangul jamo extended-B
            | '\u{F900}'..='\u{FAFF}'   // Compatibility ideographs
            | '\u{FE10}'..='\u{FE1F}'   // Vertical forms
            | '\u{FE30}'..='\u{FE4F}'   // CJK compatibility forms
            | '\u{FF00}'..='\u{FFEF}'   // Halfwidth and fullwidth forms
            | '\u{1B000}'..='\u{1B16F}' // Kana supplement and extended-A
            | '\u{1F200}'..='\u{1F2FF}' // Enclosed ideographic supplement
            | '\u{20000}'..='\u{2A6DF}' // Unified ideographs extension B
            | '\u{2A700}'..='\u{2EBEF}' // Unified ideographs extensions C-F
            | '\u{2F800}'..='\u{2FA1F}' // Compatibility ideographs supplement
            | '\u{30000}'..='\u{3134F}' // Unified ideographs extensions G-H
    )
}

/// Whether a line may break between two adjacent non-whitespace graphemes.
/// ASCII-only pairs never break: new opportunities only appear next to CJK.
fn allows_break(previous: char, next: char) -> bool {
    let (previous_class, next_class) = (break_class(previous), break_class(next));
    if previous_class == BreakClass::Glue && next_class == BreakClass::Glue {
        return false;
    }
    // 行頭禁則: no line may start with closing punctuation or a nonstarter.
    if matches!(next_class, BreakClass::CloseBracket | BreakClass::Close) {
        return false;
    }
    // 行末禁則: no line may end with an opening bracket.
    if previous_class == BreakClass::Open {
        return false;
    }
    // UAX #14 LB30 binds non-East-Asian brackets to adjacent word characters.
    // East Asian forms may break before an opening bracket or after a closing
    // bracket; the kinsoku checks above still forbid breaks on the inside.
    if previous_class == BreakClass::Glue
        && next_class == BreakClass::Open
        && !is_cjk_character(next)
    {
        return false;
    }
    if previous_class == BreakClass::CloseBracket
        && next_class == BreakClass::Glue
        && !is_cjk_character(previous)
    {
        return false;
    }
    // ASCII punctuation neither starts a line nor ends one (URLs, decimals).
    if next.is_ascii_punctuation() {
        return false;
    }
    if previous.is_ascii_punctuation() && !matches!(previous, ')' | ']' | '}') {
        return false;
    }
    true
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
        let layout = MessageLayout::new(text, width);
        assert_eq!(layout.lines.len(), reference.line_count(width).max(1));
        let area = Rect::new(0, 0, width, layout.lines.len() as u16);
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
                "cafe\u{301} 👩‍💻 🇨🇳 👍🏽",
                "word ".repeat(100).as_str(),
                "X".repeat(100).as_str(),
            ] {
                assert_parity(Text::from(source.to_owned()), width);
            }
            let text = Text::from(vec![
                Line::from(vec![
                    Span::styled("bold words ", Style::new().fg(Color::Red)),
                    Span::raw("👍 tail"),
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
        let symbols = ["a", "b", " ", "  ", "👍", "\u{a0}", "\u{200b}", "e\u{301}"];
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

    fn rows(source: &str, width: u16) -> Vec<String> {
        MessageLayout::new(Text::from(source.to_owned()), width)
            .lines
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    fn joins(source: &str, width: u16) -> Vec<Join> {
        MessageLayout::new(Text::from(source.to_owned()), width).joins
    }

    #[test]
    fn rows_say_how_the_wrap_joins_them_back() {
        // A dropped space between two words: the copy puts one back.
        assert_eq!(
            joins("hello world this is a longer sentence", 16),
            [Join::Hard, Join::Space, Join::Space]
        );
        // CJK breaks fall between characters, so nothing is put back.
        assert_eq!(joins("春眠不觉晓处处闻啼鸟", 11), [Join::Hard, Join::Glue]);
        // Hard breaks in the source stay newlines even when the row is full.
        assert_eq!(joins("one\ntwo", 80), [Join::Hard, Join::Hard]);
        assert_eq!(joins("aaa\nbbb", 3), [Join::Hard, Join::Hard]);
        assert_eq!(joins("", 10), [Join::Hard]);
    }

    #[test]
    fn cjk_text_breaks_between_characters_and_fills_the_row() {
        assert_eq!(
            rows("春眠不觉晓处处闻啼鸟", 11),
            ["春眠不觉晓", "处处闻啼鸟"]
        );
        // The reported transcripts used to strand `的` and `4` on their own rows.
        assert_eq!(
            rows(
                "既有问题： tui/ui/permission.rs:177 的 collapsible_if，与本次改动无关，未顺手修改",
                35
            ),
            [
                "既有问题： tui/ui/permission.rs:177",
                "的 collapsible_if，与本次改动无关，",
                "未顺手修改",
            ]
        );
        assert_eq!(
            rows(
                "测试：更新了 4 处受影响的快照—wide_table_wraps_without_losing_content（验证插线）。 insta 快照已更新。",
                20
            ),
            [
                "测试：更新了 4 处受",
                "影响的快照—",
                "wide_table_wraps_wit",
                "hout_losing_content",
                "（验证插线）。 insta",
                "快照已更新。",
            ]
        );
    }

    #[test]
    fn cjk_wrapping_respects_kinsoku_rules() {
        for (source, width) in [
            ("一二三四五六七八九。", 4),
            ("あいうえおかきくけこ「さしすせそ」", 5),
            ("前面文字（括注）后面文字", 7),
            ("中文，标点！符号？序列…结束。", 5),
        ] {
            let lines = MessageLayout::new(Text::from(source.to_owned()), width).lines;
            for line in &lines[1..] {
                let first = line.to_string().chars().next().unwrap();
                assert!(
                    !matches!(
                        break_class(first),
                        BreakClass::CloseBracket | BreakClass::Close
                    ),
                    "{source}: line starts with {first:?}: {line}"
                );
            }
            for line in &lines {
                let last = line.to_string().chars().next_back().unwrap();
                assert_ne!(
                    break_class(last),
                    BreakClass::Open,
                    "{source}: line ends with {last:?}: {line}"
                );
            }
        }
    }

    #[test]
    fn east_asian_brackets_break_from_adjacent_latin_words() {
        assert_eq!(rows("（中）abcdefgh", 10), ["（中）", "abcdefgh"]);
        assert_eq!(rows("abcd（中）", 6), ["abcd", "（中）"]);

        for (open, close) in [
            ('（', '）'),
            ('【', '】'),
            ('《', '》'),
            ('「', '」'),
            ('『', '』'),
            ('〈', '〉'),
            ('〔', '〕'),
            ('〖', '〗'),
            ('〘', '〙'),
            ('〚', '〛'),
            ('［', '］'),
            ('｛', '｝'),
            ('｟', '｠'),
            ('｢', '｣'),
        ] {
            let bracketed = format!("{open}中{close}");
            let source = format!("{bracketed}abcdefgh");
            assert_eq!(rows(&source, 10), [bracketed.clone(), "abcdefgh".into()]);
            let source = format!("abcd{bracketed}");
            let width = Line::from(bracketed.clone()).width().max(4) as u16;
            assert_eq!(rows(&source, width), ["abcd".into(), bracketed]);
            assert_eq!(rows(&source, 20), [source]);
            assert!(allows_break('d', open));
            assert!(allows_break(close, 'a'));
            assert!(!allows_break(open, '中'));
            assert!(!allows_break('中', close));
        }
    }

    #[test]
    fn narrow_brackets_stay_attached_to_adjacent_latin_words() {
        for (open, close) in [
            ('(', ')'),
            ('[', ']'),
            ('{', '}'),
            ('“', '”'),
            ('‘', '’'),
            ('«', '»'),
            ('‹', '›'),
        ] {
            assert!(!allows_break('d', open));
            assert!(!allows_break(close, 'a'));
            assert!(!allows_break(open, '中'));
            assert!(!allows_break('中', close));
        }
        for width in [1, 2, 3, 5, 10, 20, 80] {
            assert_parity(Text::from("(foo) bar[baz] {qux}"), width);
        }
    }

    #[test]
    fn long_ascii_tokens_stay_whole_when_cjk_breaks_around_them() {
        let token = "wide_table_wraps_without_losing_content";
        let source = format!("验证折行 {token} 快照");
        for width in [20, 41, 60, 80] {
            let layout = MessageLayout::new(Text::from(source.clone()), width);
            for line in &layout.lines {
                assert!(
                    line.width() <= usize::from(width),
                    "width={width}: {line:?} exceeds the row"
                );
            }
            if width >= token.len() as u16 {
                assert!(
                    layout
                        .lines
                        .iter()
                        .any(|line| line.to_string().contains(token)),
                    "width={width}: {token} was split"
                );
            }
        }
    }

    #[test]
    fn mixed_cjk_layouts_never_overflow_or_lose_non_whitespace() {
        let symbols = [
            "中", "文", "测", "试", "，", "。", "（", "）", "、", "「", "」", "—", "ー", "a", "b",
            "1", "-", " ", "  ",
        ];
        let mut seed = 11_u64;
        for width in [2, 3, 7, 13, 20, 35] {
            for _ in 0..100 {
                let mut source = String::new();
                for _ in 0..30 {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                    source.push_str(symbols[(seed >> 32) as usize % symbols.len()]);
                }
                let layout = MessageLayout::new(Text::from(source.clone()), width);
                for line in &layout.lines {
                    assert!(
                        line.width() <= usize::from(width),
                        "width={width} source={source:?} row={line:?}"
                    );
                }
                let expected: String = source.chars().filter(|c| !c.is_whitespace()).collect();
                let actual: String = layout
                    .lines
                    .iter()
                    .map(ToString::to_string)
                    .collect::<String>()
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect();
                assert_eq!(actual, expected, "width={width} source={source:?}");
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
        let layout = MessageLayout::new(text, area.width);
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
}
