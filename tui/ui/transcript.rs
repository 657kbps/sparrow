use super::{
    HORIZONTAL_PADDING, app::Diagnostic, message::MessageBlock, message_view::MessageView,
};
use crate::protocol::{AgentState, ConversationItem, ItemKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
};
use std::{collections::HashSet, ops::Range};

#[cfg(test)]
#[path = "transcript_test.rs"]
mod tests;

#[derive(Default)]
pub(super) struct TranscriptCache {
    session: String,
    blocks: Vec<MessageBlock>,
    /// Exclusive bottom row of each block; binary search locates the viewport.
    ends: Vec<usize>,
    active: Vec<usize>,
    dirty: bool,
    total: usize,
    viewport: usize,
    width: u16,
    limits: Option<(u16, u16)>,
    expanded: HashSet<usize>,
    thinking_regions: Vec<(Rect, usize)>,
}

impl TranscriptCache {
    /// State updates and expansion changes invalidate content, not clock ticks
    /// or scrolling. No repeated comparisons of the entire history on idle frames.
    pub fn invalidate(&mut self) {
        self.dirty = true;
    }

    pub fn update_with_diagnostics(
        &mut self,
        state: &AgentState,
        diagnostics: &[Diagnostic],
        area: Rect,
        scroll: &mut usize,
    ) {
        self.update_content(state, diagnostics, area, scroll, super::display::now_ms());
    }

    #[cfg(test)]
    fn update_at(&mut self, state: &AgentState, area: Rect, scroll: &mut usize, now: u64) {
        self.update_content(state, &[], area, scroll, now);
    }

    fn update_content(
        &mut self,
        state: &AgentState,
        diagnostics: &[Diagnostic],
        area: Rect,
        scroll: &mut usize,
        now: u64,
    ) {
        let same = self.session == state.session_id;
        if !same {
            self.blocks.clear();
            self.ends.clear();
            self.expanded.clear();
            self.thinking_regions.clear();
            *scroll = 0;
        }
        let width = area.width.saturating_sub(HORIZONTAL_PADDING * 2).max(1);
        let limits = (state.ui.thinking_max_lines, state.ui.tool_max_lines);
        let mut first_changed = self.blocks.len();
        if self.dirty || !same || self.width != width || self.limits != Some(limits) {
            let items = display_items(&state.items, diagnostics);
            self.expanded.retain(|index| {
                items
                    .get(*index)
                    .is_some_and(|item| item.kind == ItemKind::Thinking)
            });
            first_changed = self.update_blocks(state, &items, width, limits, now);
            self.dirty = false;
        }
        for &index in &self.active {
            let block = &mut self.blocks[index];
            let old_height = block.height();
            block.update_clock(second(&block.item, now), now);
            if block.height() != old_height {
                first_changed = first_changed.min(index);
            }
        }
        self.update_ends(first_changed);
        let total = self.ends.last().copied().unwrap_or(0);

        if *scroll > 0 && same && self.width == width {
            *scroll = scroll
                .saturating_add(total)
                .saturating_add(self.viewport)
                .saturating_sub(self.total)
                .saturating_sub(usize::from(area.height));
        }
        *scroll = (*scroll).min(total.saturating_sub(usize::from(area.height)));
        self.session.clone_from(&state.session_id);
        self.total = total;
        self.viewport = usize::from(area.height);
        self.width = width;
        self.limits = Some(limits);
    }

    fn update_blocks(
        &mut self,
        state: &AgentState,
        items: &[&ConversationItem],
        width: u16,
        limits: (u16, u16),
        now: u64,
    ) -> usize {
        let mut first_changed = self.blocks.len().min(items.len());
        self.active.clear();
        for (index, &item) in items.iter().enumerate() {
            if item.status.as_deref() == Some("running")
                && matches!(
                    item.kind,
                    ItemKind::Thinking | ItemKind::ToolCall | ItemKind::ToolResult
                )
            {
                self.active.push(index);
            }
            let expanded = self.expanded.contains(&index);
            let changed = self.blocks.get(index).is_none_or(|block| {
                block.item != *item || block.width != width || block.expanded != expanded
            }) || self.limits != Some(limits);
            if changed {
                let block =
                    MessageBlock::new(item, width, &state.ui, second(item, now), expanded, now);
                if index < self.blocks.len() {
                    if block.height() != self.blocks[index].height() {
                        first_changed = first_changed.min(index);
                    }
                    self.blocks[index] = block;
                } else {
                    self.blocks.push(block);
                }
            }
        }
        self.blocks.truncate(items.len());
        first_changed
    }

    fn update_ends(&mut self, from: usize) {
        self.ends.truncate(from);
        let mut position = self.ends.last().copied().unwrap_or(0);
        for block in &self.blocks[from..] {
            position += block.height();
            self.ends.push(position);
        }
    }

    fn visible_range(&self, start: usize, height: usize) -> Range<usize> {
        if height == 0 {
            return 0..0;
        }
        let from = self.ends.partition_point(|end| *end <= start);
        let end = start.saturating_add(height);
        let to = (self.ends.partition_point(|bottom| *bottom < end) + 1).min(self.blocks.len());
        from..to
    }

    pub fn toggle_thinking(&mut self, position: Position) {
        if let Some((_, index)) = self
            .thinking_regions
            .iter()
            .find(|(area, _)| area.contains(position))
        {
            if !self.expanded.remove(index) {
                self.expanded.insert(*index);
            }
            self.invalidate();
        }
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect, scroll: usize) {
        self.thinking_regions.clear();
        let start = self
            .total
            .saturating_sub(scroll)
            .saturating_sub(usize::from(area.height));
        for index in self.visible_range(start, usize::from(area.height)) {
            let position = if index == 0 { 0 } else { self.ends[index - 1] };
            let block = &self.blocks[index];
            if let Some(view) = MessageView::new(area, start, position, block.height())
                && let Some(region) = view.draw(frame, block)
            {
                self.thinking_regions.push((region, index));
            }
        }
    }
}

/// Merge diagnostics for rendering only, without mutating the core snapshot.
fn display_items<'a>(
    items: &'a [ConversationItem],
    diagnostics: &'a [Diagnostic],
) -> Vec<&'a ConversationItem> {
    let mut display = Vec::with_capacity(items.len() + diagnostics.len());
    let mut start = 0;
    for diagnostic in diagnostics {
        let end = diagnostic.after.min(items.len());
        display.extend(&items[start..end]);
        display.push(&diagnostic.item);
        start = end;
    }
    display.extend(&items[start..]);
    display
}

fn second(item: &ConversationItem, now: u64) -> Option<u64> {
    item.started_at
        .filter(|_| item.status.as_deref() == Some("running") && item.kind != ItemKind::Thinking)
        .map(|start| now.saturating_sub(start) / 1000)
}
