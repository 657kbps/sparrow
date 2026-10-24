use ratatui_textarea::{CursorMove, Input, Key, TextArea};
use std::{collections::VecDeque, ops::Deref, ops::Range, sync::Arc};

const MAX_INLINE_LINES: usize = 10;
const MAX_INLINE_CHARS: usize = 1000;

/// Only allocates display IDs. Hidden text belongs to a draft, never to the app.
#[derive(Default)]
pub(super) struct Pastes {
    latest: u64,
}

impl Pastes {
    pub(super) fn insert(&mut self, editor: &mut Draft, text: &str) {
        let lines = text.split('\n').count();
        if lines <= MAX_INLINE_LINES && text.chars().count() <= MAX_INLINE_CHARS {
            editor.insert_str(text);
            return;
        }
        self.latest += 1;
        let marker = format!("[paste #{} +{lines} lines]", self.latest);
        editor.insert_str(&marker);
        let end = editor.cursor_offset();
        editor.spans.push(Span {
            range: end - marker.len()..end,
            text: Arc::from(text),
        });
        editor.spans.sort_by_key(|span| span.range.start);
        // Redo of the insertion must restore its metadata as well as its visible text.
        if let Some(edit) = editor.edits.back_mut() {
            edit.after = editor.spans.clone();
        }
    }
}

#[derive(Clone)]
struct Span {
    /// UTF-8 byte offsets in the editor's lines joined with newlines.
    range: Range<usize>,
    text: Arc<str>,
}

#[derive(Clone)]
struct Edit {
    before: Vec<Span>,
    after: Vec<Span>,
}

/// A textarea with position-bound paste metadata and matching undo/redo metadata.
///
/// There is deliberately no DerefMut: all text mutations must update the spans.
/// History browsing clones this draft, sharing hidden strings through Arc. Replacing
/// a draft drops its hidden text, except for references in its bounded undo history,
/// its internal yank buffer, or the single browsing backup.
#[derive(Clone)]
pub struct Draft {
    area: TextArea<'static>,
    spans: Vec<Span>,
    /// Metadata for the textarea's internal cut/copy/kill buffer, not literal lookalikes.
    yank_spans: Vec<Span>,
    edits: VecDeque<Edit>,
    edit_index: usize,
}

impl Deref for Draft {
    type Target = TextArea<'static>;

    fn deref(&self) -> &Self::Target {
        &self.area
    }
}

impl Draft {
    pub(super) fn new(area: TextArea<'static>) -> Self {
        Self {
            area,
            spans: Vec::new(),
            yank_spans: Vec::new(),
            edits: VecDeque::new(),
            edit_index: 0,
        }
    }

    /// For rendering/configuration only; callers must not modify text through this.
    pub(super) fn area_mut(&mut self) -> &mut TextArea<'static> {
        &mut self.area
    }

    pub(super) fn expanded_text(&self) -> String {
        let visible = self.area.lines().join("\n");
        let mut expanded = String::new();
        let mut start = 0;
        for span in &self.spans {
            expanded.push_str(&visible[start..span.range.start]);
            expanded.push_str(&span.text);
            start = span.range.end;
        }
        expanded.push_str(&visible[start..]);
        expanded
    }

    pub fn insert_str(&mut self, text: impl AsRef<str>) -> bool {
        self.edit(|area| area.insert_str(text))
    }

    /// Splice `text` in place of `chars` characters before the cursor, like a
    /// candidate menu completing its token. The delete and the insert stay
    /// separate native edits, exactly like a selection replacement.
    pub(super) fn replace_before_cursor(&mut self, chars: usize, text: &str) -> bool {
        if chars == 0 && text.is_empty() {
            return false;
        }
        self.edit(|area| {
            // `TextArea::delete_str` eats characters after the cursor.
            for _ in 0..chars {
                area.move_cursor(CursorMove::Back);
            }
            let deleted = area.delete_str(chars);
            let inserted = area.insert_str(text);
            deleted || inserted
        })
    }

    pub fn insert_newline(&mut self) {
        self.edit(|area| {
            area.insert_newline();
            true
        });
    }

    pub fn input(&mut self, input: impl Into<Input>) -> bool {
        let input = input.into();
        match input {
            Input {
                key: Key::Char('u'),
                ctrl: true,
                alt: false,
                ..
            } => self.undo(),
            Input {
                key: Key::Char('r'),
                ctrl: true,
                alt: false,
                ..
            } => self.redo(),
            Input { key: Key::Copy, .. }
            | Input {
                key: Key::Char('c'),
                ctrl: true,
                alt: false,
                ..
            } => {
                if let Some((start, end)) = self.area.selection_range() {
                    self.yank_spans = spans_in_range(
                        &self.spans,
                        text_offset(&self.area, start)..text_offset(&self.area, end),
                    );
                }
                self.area.copy();
                false
            }
            Input {
                key: Key::Paste, ..
            }
            | Input {
                key: Key::Char('y'),
                ctrl: true,
                alt: false,
                ..
            } => {
                let yank_len = self.area.yank_text().len();
                if !self.edit(TextArea::paste) {
                    return false;
                }
                let start = self.cursor_offset() - yank_len;
                self.spans
                    .extend(self.yank_spans.iter().cloned().map(|mut span| {
                        span.range.start += start;
                        span.range.end += start;
                        span
                    }));
                self.spans.sort_by_key(|span| span.range.start);
                if let Some(edit) = self.edits.back_mut() {
                    edit.after = self.spans.clone();
                }
                true
            }
            _ => {
                let saves_yank = matches!(
                    input,
                    Input { key: Key::Cut, .. }
                        | Input {
                            key: Key::Char('x'),
                            ctrl: true,
                            alt: false,
                            ..
                        }
                ) || self.area.selection_range().is_none()
                    && matches!(
                        input,
                        Input {
                            key: Key::Char('k' | 'j' | 'w'),
                            ctrl: true,
                            alt: false,
                            ..
                        } | Input {
                            key: Key::Char('h' | 'd') | Key::Backspace | Key::Delete,
                            ctrl: false,
                            alt: true,
                            ..
                        }
                    );
                self.edit_yanking(|area| area.input(input), saves_yank)
            }
        }
    }

    pub fn move_cursor(&mut self, movement: CursorMove) {
        self.area.move_cursor(movement);
    }

    #[cfg(test)]
    pub fn select_all(&mut self) {
        self.area.select_all();
    }

    #[cfg(test)]
    pub fn delete_char(&mut self) -> bool {
        self.edit(TextArea::delete_char)
    }

    #[cfg(test)]
    pub fn delete_newline(&mut self) -> bool {
        self.edit(TextArea::delete_newline)
    }

    #[cfg(test)]
    pub fn delete_line_by_head(&mut self) -> bool {
        self.edit(TextArea::delete_line_by_head)
    }

    pub fn undo(&mut self) -> bool {
        if !self.area.undo() {
            return false;
        }
        self.edit_index -= 1;
        self.spans = self.edits[self.edit_index].before.clone();
        true
    }

    pub fn redo(&mut self) -> bool {
        if !self.area.redo() {
            return false;
        }
        self.spans = self.edits[self.edit_index].after.clone();
        self.edit_index += 1;
        true
    }

    fn cursor_offset(&self) -> usize {
        cursor_offset(&self.area)
    }

    fn edit(&mut self, operation: impl FnOnce(&mut TextArea<'static>) -> bool) -> bool {
        self.edit_yanking(operation, false)
    }

    fn edit_yanking(
        &mut self,
        operation: impl FnOnce(&mut TextArea<'static>) -> bool,
        saves_yank: bool,
    ) -> bool {
        let original = self.area.lines().join("\n");
        let modified = operation(&mut self.area);
        if !modified && self.area.lines().join("\n") == original {
            return false;
        }

        // A selection replacement creates two native edits (delete, then insert).
        // Inspect those edits on a clone, without changing the real cursor, selection,
        // yank buffer or viewport. Native undo gives the exact splice anchor, even
        // when repeated text would make a common-prefix/suffix diff ambiguous.
        let mut probe = self.area.clone();
        let mut changes = Vec::new();
        loop {
            let after = probe.lines().join("\n");
            let end = cursor_offset(&probe);
            assert!(probe.undo(), "text mutations must have a native undo entry");
            let before = probe.lines().join("\n");
            let change = if after.len() >= before.len() {
                (cursor_offset(&probe), 0, after.len() - before.len())
            } else {
                (end, before.len() - after.len(), 0)
            };
            let (start, removed, _) = change;
            let yanked = saves_yank
                && removed > 0
                && self.area.yank_text() == before[start..start + removed];
            changes.push((change, yanked));
            if before == original {
                break;
            }
        }
        for ((start, removed, inserted), yanked) in changes.into_iter().rev() {
            let before = self.spans.clone();
            let end = start + removed;
            if yanked {
                self.yank_spans = spans_in_range(&before, start..end);
            }
            self.spans.retain_mut(|span| {
                if removed == 0 && inserted == 0 || span.range.end <= start {
                    return true;
                }
                if span.range.start >= end {
                    span.range.start = span.range.start - removed + inserted;
                    span.range.end = span.range.end - removed + inserted;
                    return true;
                }
                // Editing inside a marker makes it ordinary text. Undo restores
                // the annotation; a newly typed lookalike never acquires one.
                false
            });
            // Mirror TextArea's bounded history, including edits after an undo.
            if self.edits.len() == self.area.max_histories() {
                self.edits.pop_front();
                self.edit_index = self.edit_index.saturating_sub(1);
            }
            self.edits.truncate(self.edit_index);
            self.edits.push_back(Edit {
                before,
                after: self.spans.clone(),
            });
            self.edit_index += 1;
        }
        true
    }
}

fn spans_in_range(spans: &[Span], range: Range<usize>) -> Vec<Span> {
    spans
        .iter()
        .filter(|span| span.range.start >= range.start && span.range.end <= range.end)
        .cloned()
        .map(|mut span| {
            span.range.start -= range.start;
            span.range.end -= range.start;
            span
        })
        .collect()
}

fn cursor_offset(area: &TextArea<'_>) -> usize {
    let ratatui_textarea::DataCursor(row, col) = area.cursor();
    text_offset(area, (row, col))
}

fn text_offset(area: &TextArea<'_>, (row, col): (usize, usize)) -> usize {
    area.lines()[..row]
        .iter()
        .map(|line| line.len() + 1)
        .sum::<usize>()
        + area.lines()[row]
            .char_indices()
            .nth(col)
            .map_or(area.lines()[row].len(), |(offset, _)| offset)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: usize) -> String {
        (0..lines)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn draft() -> Draft {
        Draft::new(TextArea::default())
    }

    #[test]
    fn pastes_up_to_the_thresholds_stay_inline() {
        for paste in [
            text(MAX_INLINE_LINES),
            "x".repeat(MAX_INLINE_CHARS),
            String::new(),
        ] {
            let mut pastes = Pastes::default();
            let mut area = draft();
            pastes.insert(&mut area, &paste);
            assert_eq!(area.lines().join("\n"), paste);
            assert_eq!(area.expanded_text(), paste);
        }
    }

    #[test]
    fn long_pastes_collapse_into_numbered_markers() {
        let mut pastes = Pastes::default();
        let mut area = draft();
        let long = text(12);
        let wide = "y".repeat(MAX_INLINE_CHARS + 1);
        pastes.insert(&mut area, &long);
        pastes.insert(&mut area, &wide);
        assert_eq!(
            area.lines().join("\n"),
            "[paste #1 +12 lines][paste #2 +1 lines]"
        );
        assert_eq!(area.expanded_text(), format!("{long}{wide}"));
    }

    #[test]
    fn only_position_bound_markers_expand_even_when_literals_are_identical() {
        let mut pastes = Pastes::default();
        let mut area = draft();
        let marker = "[paste #1 +12 lines]";
        area.insert_str(format!("{marker} "));
        pastes.insert(&mut area, &text(12));
        area.insert_str(format!(" {marker}"));
        area.move_cursor(CursorMove::Jump(0, (marker.len() + 1) as u16));
        area.insert_str(format!("{marker} "));
        assert_eq!(
            area.expanded_text(),
            format!("{marker} {marker} {} {marker}", text(12))
        );
    }

    #[test]
    fn stored_pastes_are_not_expanded_again() {
        let mut pastes = Pastes::default();
        let mut area = draft();
        let nested = format!("[paste #2 +12 lines]\n{}", text(11));
        pastes.insert(&mut area, &nested);
        pastes.insert(&mut area, &text(12));
        assert_eq!(area.expanded_text(), format!("{nested}{}", text(12)));
    }

    #[test]
    fn positions_follow_unicode_and_multiline_edits_and_undo_redo() {
        let mut pastes = Pastes::default();
        let mut area = draft();
        pastes.insert(&mut area, &text(12));
        area.move_cursor(CursorMove::Head);
        area.insert_str("你好\n🙂 ");
        assert_eq!(area.expanded_text(), format!("你好\n🙂 {}", text(12)));
        area.move_cursor(CursorMove::Jump(0, 1));
        area.delete_char();
        assert_eq!(area.expanded_text(), format!("好\n🙂 {}", text(12)));
        assert!(area.undo());
        assert!(area.undo());
        assert_eq!(area.expanded_text(), text(12));
        assert!(area.redo());
        assert!(area.redo());
        assert_eq!(area.expanded_text(), format!("好\n🙂 {}", text(12)));
    }

    #[test]
    fn paste_insertion_and_selection_replacement_restore_metadata_on_undo() {
        let mut pastes = Pastes::default();
        let mut area = draft();
        pastes.insert(&mut area, &text(12));
        assert!(area.undo());
        assert_eq!(area.expanded_text(), "");
        assert!(area.redo());
        assert_eq!(area.expanded_text(), text(12));
        area.select_all();
        area.insert_str("[paste #1 +12 lines]");
        assert_eq!(area.expanded_text(), "[paste #1 +12 lines]");
        assert!(area.undo());
        assert_eq!(area.expanded_text(), "");
        assert!(area.undo());
        assert_eq!(area.expanded_text(), text(12));
        assert!(area.redo());
        assert!(area.redo());
        assert_eq!(area.expanded_text(), "[paste #1 +12 lines]");
    }

    #[test]
    fn replace_before_cursor_splices_like_a_selection_replacement() {
        let mut area = draft();
        area.insert_str("see @ma");
        assert!(area.replace_before_cursor(2, "src/main.rs "));
        assert_eq!(area.lines().join("\n"), "see @src/main.rs ");
        assert!(!area.replace_before_cursor(0, ""));
        // The delete and the insert undo separately, then redo.
        assert!(area.undo());
        assert_eq!(area.lines().join("\n"), "see @");
        assert!(area.undo());
        assert_eq!(area.lines().join("\n"), "see @ma");
        assert!(area.redo());
        assert!(area.redo());
        assert_eq!(area.lines().join("\n"), "see @src/main.rs ");
    }

    #[test]
    fn replacing_before_the_cursor_keeps_paste_metadata_attached() {
        let mut pastes = Pastes::default();
        let mut area = draft();
        pastes.insert(&mut area, &text(12));
        area.insert_str(" @ma");
        assert!(area.replace_before_cursor(2, "src/ "));
        assert_eq!(area.expanded_text(), format!("{} @src/ ", text(12)));
    }

    #[test]
    fn edited_marker_is_literal_and_undo_restores_it_without_recognizing_lookalikes() {
        let mut pastes = Pastes::default();
        let mut area = draft();
        pastes.insert(&mut area, &text(12));
        area.delete_char();
        assert_eq!(area.expanded_text(), "[paste #1 +12 lines");
        area.insert_str("]");
        assert_eq!(area.expanded_text(), "[paste #1 +12 lines]");
        assert!(area.undo());
        assert!(area.undo());
        assert_eq!(area.expanded_text(), text(12));
    }

    fn control(key: char) -> Input {
        Input {
            key: Key::Char(key),
            ctrl: true,
            ..Input::default()
        }
    }

    #[test]
    fn native_cut_and_paste_restore_only_the_copied_annotations() {
        let mut pastes = Pastes::default();
        let mut area = draft();
        let marker = "[paste #1 +12 lines]";
        pastes.insert(&mut area, &text(12));
        area.insert_str(format!(" {marker}"));
        let expected = format!("{} {marker}", text(12));
        area.select_all();
        assert!(area.input(control('x')));
        assert_eq!(area.expanded_text(), "");
        assert!(area.input(control('y')));
        assert_eq!(area.expanded_text(), expected);
        assert!(area.undo());
        assert!(area.undo());
        assert_eq!(area.expanded_text(), expected);
        assert!(area.redo());
        assert!(area.redo());
        assert_eq!(area.expanded_text(), expected);
    }

    #[test]
    fn native_kill_buffer_preserves_pastes_and_literal_copies_clear_its_metadata() {
        let mut pastes = Pastes::default();
        let mut area = draft();
        pastes.insert(&mut area, &text(12));
        area.move_cursor(CursorMove::Head);
        assert!(area.input(control('k')));
        assert!(area.input(control('y')));
        assert_eq!(area.expanded_text(), text(12));
        area.select_all();
        area.insert_str("[paste #1 +12 lines]");
        area.select_all();
        assert!(!area.input(Input {
            key: Key::Copy,
            ..Input::default()
        }));
        assert!(area.input(control('y')));
        assert_eq!(
            area.expanded_text(),
            "[paste #1 +12 lines][paste #1 +12 lines]"
        );
    }

    #[test]
    fn empty_selection_replacement_still_tracks_the_native_deletion() {
        let mut pastes = Pastes::default();
        let mut area = draft();
        pastes.insert(&mut area, &text(12));
        area.select_all();
        assert!(area.insert_str(""));
        assert_eq!(area.expanded_text(), "");
        assert!(area.undo());
        assert_eq!(area.expanded_text(), text(12));
    }

    #[test]
    fn replacing_a_paste_with_another_paste_has_independent_undo_metadata() {
        let mut pastes = Pastes::default();
        let mut area = draft();
        pastes.insert(&mut area, &text(12));
        area.select_all();
        pastes.insert(&mut area, &text(13));
        assert_eq!(area.expanded_text(), text(13));
        assert!(area.undo());
        assert_eq!(area.expanded_text(), "");
        assert!(area.undo());
        assert_eq!(area.expanded_text(), text(12));
        assert!(area.redo());
        assert!(area.redo());
        assert_eq!(area.expanded_text(), text(13));
    }

    #[test]
    fn repeated_history_recall_releases_old_content_and_preserves_the_browsing_backup() {
        use crate::{
            protocol::{ConversationItem, ItemKind},
            ui::input_history::InputHistory,
        };
        let items = vec![ConversationItem {
            kind: ItemKind::User,
            text: text(12),
            tool_name: None,
            command: None,
            output: None,
            file_preview: None,
            status: None,
            started_at: None,
            finished_at: None,
        }];
        let mut pastes = Pastes::default();
        let mut area = draft();
        pastes.insert(&mut area, &text(13));
        let original = Arc::downgrade(&area.spans[0].text);
        let mut history = InputHistory::default();
        for _ in 0..100 {
            history.previous(&items, &mut area, &mut pastes);
            let recalled = Arc::downgrade(&area.spans[0].text);
            assert_eq!(area.expanded_text(), text(12));
            history.next(&items, &mut area, &mut pastes);
            assert!(recalled.upgrade().is_none());
            assert_eq!(area.expanded_text(), text(13));
        }
        assert!(original.upgrade().is_some());
        drop(area);
        assert!(original.upgrade().is_none());
    }

    #[test]
    fn hidden_text_is_shared_by_backups_and_released_with_the_draft() {
        let mut pastes = Pastes::default();
        let mut area = draft();
        pastes.insert(&mut area, &text(12));
        let content = Arc::downgrade(&area.spans[0].text);
        let backup = area.clone();
        assert!(Arc::ptr_eq(&area.spans[0].text, &backup.spans[0].text));
        drop(area);
        assert!(content.upgrade().is_some());
        drop(backup);
        assert!(content.upgrade().is_none());
        let mut next = draft();
        pastes.insert(&mut next, "[paste #1 +12 lines]");
        assert_eq!(next.expanded_text(), "[paste #1 +12 lines]");
    }

    #[test]
    fn mixed_native_edits_keep_annotation_positions_and_history_in_sync() {
        use rand::{RngExt, SeedableRng};
        let mut rng = rand::rngs::StdRng::seed_from_u64(42);
        let mut pastes = Pastes::default();
        let mut area = draft();
        for _ in 0..500 {
            match rng.random_range(0..16) {
                0 => pastes.insert(&mut area, &text(12)),
                1 => {
                    area.insert_str("[paste #1 +12 lines]");
                }
                2 => {
                    area.insert_str("你好\n🙂 ");
                }
                3 => area.insert_newline(),
                4 => area.select_all(),
                5 => area.move_cursor(CursorMove::Head),
                6 => area.move_cursor(CursorMove::End),
                7 => {
                    area.input(Input {
                        key: Key::Left,
                        ..Input::default()
                    });
                }
                8 => {
                    area.input(Input {
                        key: Key::Delete,
                        ..Input::default()
                    });
                }
                9 => {
                    area.input(Input {
                        key: Key::Backspace,
                        ..Input::default()
                    });
                }
                10 => {
                    area.input(control('w'));
                }
                11 => {
                    area.input(control('k'));
                }
                12 => {
                    area.input(control('x'));
                }
                13 => {
                    area.input(control('y'));
                }
                14 => {
                    area.undo();
                }
                _ => {
                    area.redo();
                }
            }
            let visible = area.lines().join("\n");
            let expanded = area.expanded_text();
            let mut end = 0;
            for span in &area.spans {
                assert!(span.range.start >= end);
                let marker = &visible[span.range.clone()];
                assert!(marker.starts_with("[paste #") && marker.ends_with(" lines]"));
                end = span.range.end;
            }
            if area.undo() {
                assert!(area.redo());
                assert_eq!(area.lines().join("\n"), visible);
                assert_eq!(area.expanded_text(), expanded);
            }
        }
    }

    #[test]
    fn bounded_undo_history_releases_deleted_pastes_and_supports_a_new_branch() {
        let mut pastes = Pastes::default();
        let mut area = draft();
        pastes.insert(&mut area, &text(12));
        let content = Arc::downgrade(&area.spans[0].text);
        area.select_all();
        area.insert_str("literal");
        for _ in 0..area.max_histories() {
            area.insert_str("x");
        }
        assert!(content.upgrade().is_none());
        assert!(area.undo());
        area.insert_str("y");
        assert!(!area.redo());
        while area.undo() {}
        while area.redo() {}
        assert!(area.expanded_text().ends_with('y'));
    }
}
