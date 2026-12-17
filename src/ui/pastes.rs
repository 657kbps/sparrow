use crate::protocol::UserImage;
use ratatui_textarea::{CursorMove, Input, Key, TextArea};
use serde_json::{Value, json};
use std::{collections::VecDeque, ops::Deref, ops::Range, sync::Arc};

const MAX_INLINE_LINES: usize = 10;
const MAX_INLINE_CHARS: usize = 1000;

/// Only allocates display IDs. Hidden text belongs to a draft, never to the app.
#[derive(Default)]
pub(super) struct Pastes {
    latest: u64,
    latest_image: u64,
}

#[derive(Clone, Debug)]
pub(super) struct ImageAttachment {
    pub placeholder: String,
    pub url: String,
}

impl ImageAttachment {
    fn part(&self) -> Value {
        json!({
            "type": "image_url",
            "image_url": {"url": self.url},
            "sparrow": {"placeholder": self.placeholder},
        })
    }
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
            hidden: Hidden::Text(Arc::from(text)),
        });
        editor.spans.sort_by_key(|span| span.range.start);
        // Redo of the insertion must restore its metadata as well as its visible text.
        if let Some(edit) = editor.edits.back_mut() {
            edit.after = editor.spans.clone();
        }
    }

    pub(super) fn insert_image(&mut self, editor: &mut Draft, url: String) {
        self.latest_image += 1;
        let placeholder = format!("[image #{}]", self.latest_image);
        editor.insert_image(Arc::new(ImageAttachment { placeholder, url }));
    }

    fn observe_image(&mut self, placeholder: &str) {
        if let Some(id) = placeholder
            .strip_prefix("[image #")
            .and_then(|rest| rest.strip_suffix(']'))
            .and_then(|id| id.parse::<u64>().ok())
        {
            self.latest_image = self.latest_image.max(id);
        }
    }
}

/// Rebuild a draft from an item or restored input. Images missing on disk stay as
/// literal placeholders and report the loss instead of silently dropping text.
pub(super) fn restore_message(
    area: &mut Draft,
    pastes: &mut Pastes,
    text: &str,
    images: &[UserImage],
    directory: &std::path::Path,
) -> bool {
    if images.is_empty() {
        pastes.insert(area, text);
        return false;
    }
    let mut rest = text;
    let mut missing = false;
    for image in images {
        pastes.observe_image(&image.placeholder);
        let Some(index) = rest.find(&image.placeholder) else {
            continue;
        };
        let (before, marker_and_after) = rest.split_at(index);
        if !before.is_empty() {
            pastes.insert(area, before);
        }
        rest = &marker_and_after[image.placeholder.len()..];
        let loaded = (|| {
            let path = directory.join(&image.file);
            let bytes = std::fs::read(path).ok()?;
            let extension = std::path::Path::new(&image.file).extension()?.to_str()?;
            let mime = crate::core::images::user_image_mime(extension)?;
            Some(ImageAttachment {
                placeholder: image.placeholder.clone(),
                url: crate::core::images::data_url(&bytes, mime),
            })
        })();
        match loaded {
            Some(attachment) => area.insert_image(Arc::new(attachment)),
            None => {
                missing = true;
                area.insert_str(&image.placeholder);
            }
        }
    }
    if !rest.is_empty() {
        pastes.insert(area, rest);
    }
    missing
}

#[derive(Clone)]
enum Hidden {
    Text(Arc<str>),
    Image(Arc<ImageAttachment>),
}

#[derive(Clone)]
struct Span {
    /// UTF-8 byte offsets in the editor's lines joined with newlines.
    range: Range<usize>,
    hidden: Hidden,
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
            match &span.hidden {
                Hidden::Text(text) => expanded.push_str(text),
                Hidden::Image(_) => {
                    expanded.push_str(&visible[span.range.start..span.range.end]);
                }
            }
            start = span.range.end;
        }
        expanded.push_str(&visible[start..]);
        expanded
    }

    pub(super) fn attachments(&self) -> Vec<Value> {
        self.spans
            .iter()
            .filter_map(|span| match &span.hidden {
                Hidden::Image(image) => Some(image.part()),
                Hidden::Text(_) => None,
            })
            .collect()
    }

    fn insert_image(&mut self, image: Arc<ImageAttachment>) {
        self.insert_str(&image.placeholder);
        let end = self.cursor_offset();
        let start = end - image.placeholder.len();
        self.spans.push(Span {
            range: start..end,
            hidden: Hidden::Image(image),
        });
        self.spans.sort_by_key(|span| span.range.start);
        if let Some(edit) = self.edits.back_mut() {
            edit.after = self.spans.clone();
        }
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

    fn span_text(span: &Span) -> &Arc<str> {
        match &span.hidden {
            Hidden::Text(text) => text,
            Hidden::Image(_) => panic!("expected paste text"),
        }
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
            images: vec![],
            tool_name: None,
            command: None,
            output: None,
            status: None,
            started_at: None,
            finished_at: None,
        }];
        let mut pastes = Pastes::default();
        let mut area = draft();
        pastes.insert(&mut area, &text(13));
        let original = Arc::downgrade(span_text(&area.spans[0]));
        let mut history = InputHistory::default();
        let directory = tempfile::tempdir().unwrap();
        for _ in 0..100 {
            history.previous(&items, &mut area, &mut pastes, directory.path());
            let recalled = Arc::downgrade(span_text(&area.spans[0]));
            assert_eq!(area.expanded_text(), text(12));
            history.next(&items, &mut area, &mut pastes, directory.path());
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
        let content = Arc::downgrade(span_text(&area.spans[0]));
        let backup = area.clone();
        assert!(Arc::ptr_eq(
            span_text(&area.spans[0]),
            span_text(&backup.spans[0])
        ));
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
                match &span.hidden {
                    Hidden::Text(_) => {
                        assert!(marker.starts_with("[paste #") && marker.ends_with(" lines]"));
                    }
                    Hidden::Image(_) => {
                        assert!(marker.starts_with("[image #") && marker.ends_with(']'));
                    }
                }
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
        let content = Arc::downgrade(span_text(&area.spans[0]));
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

    #[test]
    fn image_markers_keep_attachments_bound_to_their_range_and_undo() {
        let mut pastes = Pastes::default();
        let mut area = draft();
        area.insert_str("look ");
        pastes.insert_image(&mut area, "data:image/png;base64,AA==".into());
        area.insert_str(" please");
        assert_eq!(area.lines().join("\n"), "look [image #1] please");
        assert_eq!(area.expanded_text(), "look [image #1] please");
        assert_eq!(
            area.attachments(),
            vec![json!({
                "type": "image_url",
                "image_url": {"url": "data:image/png;base64,AA=="},
                "sparrow": {"placeholder": "[image #1]"},
            })]
        );
        // Editing inside the marker makes it ordinary text; undo restores the attachment.
        area.move_cursor(CursorMove::Jump(0, 8));
        area.delete_char();
        assert!(area.attachments().is_empty());
        assert!(area.undo());
        assert_eq!(area.attachments().len(), 1);
        assert!(area.redo());
        assert!(area.attachments().is_empty());
        assert!(area.undo());
        assert_eq!(area.attachments().len(), 1);
        assert!(area.undo());
        assert_eq!(area.lines().join("\n"), "look [image #1]");
        assert!(area.undo());
        assert_eq!(area.lines().join("\n"), "look ");
        assert!(area.attachments().is_empty());
        assert!(area.redo());
        assert_eq!(area.attachments().len(), 1);
        // Literal lookalikes never acquire attachment metadata.
        area.insert_str(" [image #1]");
        assert_eq!(area.attachments().len(), 1);
    }

    #[test]
    fn image_attachments_survive_copy_yank_and_repeated_history_recall() {
        let mut pastes = Pastes::default();
        let mut area = draft();
        pastes.insert_image(&mut area, "data:image/png;base64,AA==".into());
        assert!(area.undo());
        assert!(area.attachments().is_empty());
        assert!(area.redo());
        assert_eq!(area.attachments().len(), 1);
        area.select_all();
        assert!(area.input(control('x')));
        assert!(area.attachments().is_empty());
        assert!(area.input(control('y')));
        assert_eq!(area.attachments().len(), 1);
        assert_eq!(area.lines().join("\n"), "[image #1]");
    }

    #[test]
    fn restored_messages_load_images_and_keep_missing_placeholders_with_a_warning() {
        let directory = tempfile::tempdir().unwrap();
        let bytes = b"GIF89a".to_vec();
        let url = crate::core::images::data_url(&bytes, "image/gif");
        let file = crate::core::images::asset_name(&url).unwrap();
        crate::core::images::write_asset(directory.path(), &url, &bytes).unwrap();
        let images = vec![UserImage {
            file: file.clone(),
            placeholder: "[image #1]".into(),
        }];
        let mut pastes = Pastes::default();
        let mut area = draft();
        assert!(!restore_message(
            &mut area,
            &mut pastes,
            "see [image #1] now",
            &images,
            directory.path()
        ));
        assert_eq!(area.lines().join("\n"), "see [image #1] now");
        assert_eq!(area.attachments().len(), 1);
        assert_eq!(area.attachments()[0]["image_url"]["url"], url);

        let mut area = draft();
        std::fs::remove_file(directory.path().join(&file)).unwrap();
        assert!(restore_message(
            &mut area,
            &mut pastes,
            "see [image #1] now",
            &images,
            directory.path()
        ));
        assert_eq!(area.lines().join("\n"), "see [image #1] now");
        assert!(area.attachments().is_empty());
    }

    #[test]
    fn restored_messages_collapse_long_text_around_images() {
        let directory = tempfile::tempdir().unwrap();
        let bytes = b"GIF89a".to_vec();
        let url = crate::core::images::data_url(&bytes, "image/gif");
        let file = crate::core::images::asset_name(&url).unwrap();
        crate::core::images::write_asset(directory.path(), &url, &bytes).unwrap();
        let long_prefix = text(12);
        let long_suffix = text(12);
        let full = format!("{long_prefix}\n[image #1]\n{long_suffix}");
        let mut pastes = Pastes::default();
        let mut area = draft();
        assert!(!restore_message(
            &mut area,
            &mut pastes,
            &full,
            &[UserImage {
                file,
                placeholder: "[image #1]".into(),
            }],
            directory.path()
        ));
        assert!(area.lines().join("\n").contains("[paste #1"));
        assert!(area.lines().join("\n").contains("[image #1]"));
        assert!(area.lines().join("\n").contains("[paste #2"));
        assert_eq!(area.expanded_text(), full);
        assert_eq!(area.attachments().len(), 1);
    }
}
