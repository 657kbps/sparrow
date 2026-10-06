use super::{
    HORIZONTAL_PADDING, app::LocalMessage, compaction, display, message::MessageBlock,
    message_view::MessageView, tool,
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
    /// Relative completion labels must age even when no state update arrives.
    day: Option<chrono::NaiveDate>,
    expanded: HashSet<usize>,
    toggle_regions: Vec<(Rect, usize)>,
}

impl TranscriptCache {
    /// State updates and expansion changes invalidate content, not clock ticks
    /// or scrolling. No repeated comparisons of the entire history on idle frames.
    pub fn invalidate(&mut self) {
        self.dirty = true;
    }

    pub fn update_with_local_messages(
        &mut self,
        state: &AgentState,
        diagnostics: &[LocalMessage],
        help: Option<&LocalMessage>,
        area: Rect,
        scroll: &mut usize,
    ) {
        self.update_content(
            state,
            diagnostics,
            help,
            area,
            scroll,
            super::display::now_ms(),
        );
    }

    #[cfg(test)]
    fn update_at(&mut self, state: &AgentState, area: Rect, scroll: &mut usize, now: u64) {
        self.update_content(state, &[], None, area, scroll, now);
    }

    fn update_content(
        &mut self,
        state: &AgentState,
        diagnostics: &[LocalMessage],
        help: Option<&LocalMessage>,
        area: Rect,
        scroll: &mut usize,
        now: u64,
    ) {
        let same = self.session == state.session_id;
        if !same {
            self.blocks.clear();
            self.ends.clear();
            self.expanded.clear();
            self.toggle_regions.clear();
            *scroll = 0;
        }
        let width = area.width.saturating_sub(HORIZONTAL_PADDING * 2).max(1);
        let day = display::local_time(now).map(|date| date.date_naive());
        let day_changed = self.day != day;
        let mut first_changed = self.blocks.len();
        if self.dirty || !same || self.width != width || day_changed {
            let items = display_items(&state.items, diagnostics, help);
            self.expanded.retain(|index| {
                items.get(*index).is_some_and(|item| {
                    (item.kind == ItemKind::Thinking
                        || (tool::is_tool(item) && tool::finished(item)))
                        && self.blocks.get(*index).is_some_and(|block| {
                            block.item.kind == item.kind
                                && block.item.tool_name == item.tool_name
                                && block.item.command == item.command
                        })
                })
            });
            first_changed = self.update_blocks(&items, width, now, day_changed);
            self.dirty = false;
        }
        for &index in &self.active {
            self.blocks[index].update_clock(now);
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
        self.day = day;
    }

    fn update_blocks(
        &mut self,
        items: &[&ConversationItem],
        width: u16,
        now: u64,
        day_changed: bool,
    ) -> usize {
        let mut first_changed = self.blocks.len().min(items.len());
        self.active.clear();
        for (index, &item) in items.iter().enumerate() {
            if (item.status.as_deref() == Some("running")
                && matches!(
                    item.kind,
                    ItemKind::Thinking | ItemKind::ToolCall | ItemKind::ToolResult
                ))
                || (tool::is_retry(item) && item.status.as_deref() == Some("retrying"))
                || (compaction::is_compaction(item)
                    && matches!(
                        item.status.as_deref(),
                        Some("compacting" | "creatingWorktree")
                    ))
            {
                self.active.push(index);
            }
            let expanded = self.expanded.contains(&index);
            let changed = self.blocks.get(index).is_none_or(|block| {
                block.item != *item
                    || block.width != width
                    || block.expanded != expanded
                    || (day_changed
                        && item.kind == ItemKind::Notice
                        && item.status.as_deref() == Some("worked"))
            });
            if changed {
                let block = MessageBlock::new(item, width, expanded, now);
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

    /// Scroll offset (lines from the bottom) that puts the User or Assistant
    /// message before the current one at the top of the viewport. Returns `None`
    /// when there is no earlier message to jump to.
    pub fn jump_to_prev_message(&self, scroll: usize, area: Rect) -> Option<usize> {
        let (_current, previous) = self.message_tops(scroll, area);
        previous.map(|top| self.scroll_for_top(top, area))
    }

    /// Current message is the User or Assistant block whose top row is nearest to
    /// the viewport top. Returns the top row of the current message and of the
    /// nearest User/Assistant message strictly above it.
    fn message_tops(&self, scroll: usize, area: Rect) -> (Option<usize>, Option<usize>) {
        let start = self
            .total
            .saturating_sub(scroll)
            .saturating_sub(usize::from(area.height));
        // Top rows of all User/Assistant blocks in ascending order.
        let tops: Vec<usize> = self
            .ends
            .iter()
            .enumerate()
            .filter_map(|(index, &end)| {
                let top = if index == 0 { 0 } else { self.ends[index - 1] };
                (top < end
                    && matches!(
                        self.blocks[index].item.kind,
                        ItemKind::User | ItemKind::Assistant
                    ))
                .then_some(top)
            })
            .collect();
        // The current message is the one whose top is nearest to the viewport top.
        // On a tie the earlier message wins, so a message sitting exactly at the top
        // edge stays current.
        let position = tops
            .iter()
            .enumerate()
            .min_by_key(|&(index, &top)| (top.abs_diff(start), index))
            .map(|(index, _)| index);
        let current = position.and_then(|i| tops.get(i).copied());
        let previous = position
            .and_then(|i| i.checked_sub(1))
            .and_then(|i| tops.get(i).copied());
        (current, previous)
    }

    /// Scroll offset that brings `top` to the top of the viewport, clamped to the
    /// scrollable range.
    fn scroll_for_top(&self, top: usize, area: Rect) -> usize {
        let height = usize::from(area.height);
        let target = self.total.saturating_sub(top).saturating_sub(height);
        target.min(self.total.saturating_sub(height))
    }

    pub fn toggle_expansion(&mut self, position: Position) {
        if let Some((_, index)) = self
            .toggle_regions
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
        self.toggle_regions.clear();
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
                self.toggle_regions.push((region, index));
            }
        }
    }
}

/// Merge temporary UI messages for rendering only, without mutating the core snapshot.
fn display_items<'a>(
    items: &'a [ConversationItem],
    diagnostics: &'a [LocalMessage],
    help: Option<&'a LocalMessage>,
) -> Vec<&'a ConversationItem> {
    let mut messages: Vec<_> = diagnostics.iter().chain(help).collect();
    messages.sort_by_key(|message| message.after);
    let mut display = Vec::with_capacity(items.len() + messages.len());
    let mut start = 0;
    for message in messages {
        let end = message.after.min(items.len());
        display.extend(&items[start..end]);
        display.push(&message.item);
        start = end;
    }
    display.extend(&items[start..]);
    // Creation has a dedicated fullscreen view; successful notices remain stored,
    // but neither status belongs in the visible conversation.
    display.retain(|item| {
        item.kind != ItemKind::Notice
            || !matches!(
                item.status.as_deref(),
                Some("creatingWorktree" | "worktreeCreated")
            )
    });
    display
}
