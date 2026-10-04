use super::input::editor;
use crate::protocol::{ConversationItem, ItemKind};
use ratatui_textarea::{CursorMove, TextArea};

/// Browse the current session's acknowledged user messages, preserving the draft.
#[derive(Default)]
pub(super) struct InputHistory {
    position: Option<usize>,
    draft: Option<TextArea<'static>>,
}

impl InputHistory {
    pub fn browsing(&self) -> bool {
        self.position.is_some()
    }

    pub fn reset(&mut self) {
        self.position = None;
        self.draft = None;
    }

    pub fn previous(&mut self, items: &[ConversationItem], area: &mut TextArea<'static>) {
        let end = self.position.unwrap_or(items.len()).min(items.len());
        let Some(position) = items[..end]
            .iter()
            .rposition(|item| item.kind == ItemKind::User)
        else {
            return;
        };
        if self.position.is_none() {
            self.draft = Some(area.clone());
        }
        self.position = Some(position);
        *area = editor();
        area.insert_str(&items[position].text);
        // Start at the top so another Up immediately recalls an older message.
        area.move_cursor(CursorMove::Jump(0, 0));
    }

    pub fn next(&mut self, items: &[ConversationItem], area: &mut TextArea<'static>) {
        let Some(position) = self.position else {
            return;
        };
        if let Some(position) = items
            .iter()
            .enumerate()
            .skip(position + 1)
            .find_map(|(index, item)| (item.kind == ItemKind::User).then_some(index))
        {
            self.position = Some(position);
            *area = editor();
            // Down recalls at the end, allowing another Down to continue forward.
            area.insert_str(&items[position].text);
        } else {
            *area = self.draft.take().unwrap_or_else(editor);
            self.position = None;
        }
    }
}
