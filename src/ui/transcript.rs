use super::{
    HORIZONTAL_PADDING,
    app::LocalMessage,
    compaction, display,
    message::MessageBlock,
    message_layout::Wraps,
    message_view::MessageView,
    source_map::{BlockRows, Blocks},
    tool,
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
    dirty_from: usize,
    total: usize,
    viewport: usize,
    /// Transcript budget including input and temporary menu reservations, so
    /// editor resizing and menu changes do not get mistaken for status band changes.
    base_viewport: usize,
    width: u16,
    /// Relative completion labels must age even when no state update arrives.
    day: Option<chrono::NaiveDate>,
    expanded: HashSet<usize>,
    toggle_regions: Vec<(Rect, usize)>,
    /// A toggle inserts or removes rows below the clicked name. The next reflow
    /// keeps the viewport top even while pinned to the bottom, so the name never
    /// jumps on screen.
    anchor: bool,
    /// Rows the conversation rests above the viewport bottom. The band hands its own
    /// rows back when it goes away; holding them blank keeps the visible messages in
    /// place instead of sliding them down, and new content fills them before the tail
    /// scrolls again.
    pub(super) slack: usize,
}

impl TranscriptCache {
    /// State updates and expansion changes invalidate content, not clock ticks
    /// or scrolling. No repeated comparisons of the entire history on idle frames.
    pub fn invalidate(&mut self) {
        self.dirty = true;
        self.dirty_from = 0;
    }

    pub fn invalidate_from(&mut self, item_index: usize) {
        if self.dirty {
            self.dirty_from = self.dirty_from.min(item_index);
        } else {
            self.dirty = true;
            self.dirty_from = item_index;
        }
    }

    pub fn update_with_local_messages<'a>(
        &mut self,
        state: &'a AgentState,
        diagnostics: &'a [LocalMessage],
        transient: impl IntoIterator<Item = &'a LocalMessage>,
        viewport: Viewport,
        scroll: &mut usize,
    ) {
        self.update_content(
            state,
            diagnostics,
            transient,
            viewport,
            scroll,
            super::display::now_ms(),
        );
    }

    #[cfg(test)]
    fn update_at(&mut self, state: &AgentState, area: Rect, scroll: &mut usize, now: u64) {
        self.update_content(
            state,
            &[],
            None,
            Viewport {
                area,
                band_rows: 0,
                menu_rows: 0,
                input_rows: 0,
            },
            scroll,
            now,
        );
    }

    fn update_content<'a>(
        &mut self,
        state: &'a AgentState,
        diagnostics: &'a [LocalMessage],
        transient: impl IntoIterator<Item = &'a LocalMessage>,
        viewport: Viewport,
        scroll: &mut usize,
        now: u64,
    ) {
        let Viewport {
            area,
            band_rows,
            menu_rows,
            input_rows,
        } = viewport;
        let height = usize::from(area.height);
        let base = height
            .saturating_add(usize::from(menu_rows))
            .saturating_add(usize::from(input_rows));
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
            let item_from = if !same || self.width != width || day_changed {
                0
            } else {
                self.dirty_from
            };
            let (items, display_from) =
                display_items_with_offset(&state.items, diagnostics, transient, item_from);
            let start_from = display_from.min(self.blocks.len()).min(items.len());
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
            first_changed = self.update_blocks(&items, start_from, width, now, day_changed);
            self.dirty = false;
            self.dirty_from = 0;
        }
        for &index in &self.active {
            self.blocks[index].update_clock(now);
        }
        self.update_ends(first_changed);
        let total = self.ends.last().copied().unwrap_or(0);

        if (*scroll > 0 || self.anchor) && same && self.width == width {
            *scroll = scroll
                .saturating_add(total)
                .saturating_add(self.viewport)
                .saturating_sub(self.total)
                .saturating_sub(height);
        } else if same && self.width == width {
            // Rows the band hands back stay blank below the conversation: sliding the
            // messages down for a layout change would move everything the user reads.
            // Growth spends the slack first, so the tail still follows without a jump.
            // Editor resizing, menu open/close and tab switching adjust visible height
            // without changing the base budget, so these deltas do not create slack.
            self.slack = self
                .slack
                .saturating_add(base.saturating_sub(self.base_viewport))
                .saturating_sub(self.base_viewport.saturating_sub(base))
                .saturating_sub(total.saturating_sub(self.total));
        } else {
            self.slack = 0;
        }
        // Layout changes must bound slack even while scrolling or expansion-anchored.
        // Compensate for removed slack so the same content stays at the viewport top.
        let slack = self
            .slack
            .min(usize::from(band_rows))
            .min(resting_limit(height, total));
        *scroll = scroll.saturating_sub(self.slack - slack);
        self.slack = slack;
        self.anchor = false;
        *scroll = (*scroll).min((total + self.slack).saturating_sub(height));
        self.session.clone_from(&state.session_id);
        self.total = total;
        self.viewport = height;
        self.base_viewport = base;
        self.width = width;
        self.day = day;
    }

    fn update_blocks(
        &mut self,
        items: &[&ConversationItem],
        start_from: usize,
        width: u16,
        now: u64,
        day_changed: bool,
    ) -> usize {
        let mut first_changed = self.blocks.len().min(items.len());
        self.active.retain(|&index| index < start_from);
        for (offset, &item) in items[start_from..].iter().enumerate() {
            let index = start_from + offset;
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

    /// First content row drawn at the top of a `height`-row viewport scrolled `scroll`
    /// rows up from the bottom. The slack lifts the conversation off that bottom edge.
    fn start(&self, scroll: usize, height: usize) -> usize {
        (self.total + self.slack)
            .saturating_sub(scroll)
            .saturating_sub(height)
    }

    /// Scroll offset (lines from the bottom) that puts the message before the
    /// current one at the top of the viewport. Returns `None` when there is no
    /// earlier message to jump to.
    pub fn jump_to_prev_message(&self, scroll: usize, area: Rect) -> Option<usize> {
        let (_current, previous) = self.message_tops(scroll, area);
        previous.map(|top| self.scroll_for_top(top, area))
    }

    /// Jump targets are the user message and the ending message of every agent
    /// turn: the last agent message before the next user message. Intermediate
    /// agent messages, tool blocks and the notices that trail the ending message
    /// are skipped. Returns the top row of the current target and of the nearest
    /// target strictly above it.
    fn message_tops(&self, scroll: usize, area: Rect) -> (Option<usize>, Option<usize>) {
        let start = self.start(scroll, usize::from(area.height));
        let mut tops: Vec<usize> = Vec::new();
        let mut ending = None;
        for (index, block) in self.blocks.iter().enumerate() {
            let top = if index == 0 { 0 } else { self.ends[index - 1] };
            if top >= self.ends[index] {
                continue;
            }
            match block.item.kind {
                ItemKind::User => {
                    if let Some(last) = ending.take() {
                        tops.push(last);
                    }
                    tops.push(top);
                }
                ItemKind::Assistant => ending = Some(top),
                _ => {}
            }
        }
        if let Some(last) = ending {
            tops.push(last);
        }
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
        let end = self.total + self.slack;
        let target = end.saturating_sub(top).saturating_sub(height);
        target.min(end.saturating_sub(height))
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
            self.anchor = true;
            self.invalidate();
        }
    }

    /// Draw the visible rows, report the rows the terminal wrapped inside a logical
    /// line, and report the visible blocks with the rows of their bodies.
    ///
    /// The wraps let copying join a wrapped line back; the blocks let it give the lines
    /// the selection takes whole back as they were written, and keep the card a block
    /// draws its body in (its heading, its padding) out of the text.
    pub fn draw(&mut self, frame: &mut Frame, area: Rect, scroll: usize) -> (Wraps, Blocks) {
        self.toggle_regions.clear();
        let mut wraps = Vec::new();
        let mut blocks = Vec::new();
        let start = self.start(scroll, usize::from(area.height));
        let height = usize::from(area.height);
        for index in self.visible_range(start, height) {
            let position = if index == 0 { 0 } else { self.ends[index - 1] };
            let block = &self.blocks[index];
            let Some(view) = MessageView::new(area, start, position, block.height()) else {
                continue;
            };
            let region = view.draw(frame, block, &mut wraps);
            if block.toggleable() {
                self.toggle_regions.push((region, index));
            }
            // The rows of the body inside the block, with the text they were rendered
            // from: a selection over them copies that text instead of the rows, and the
            // rows of the card outside them (the heading, the padding) are not text.
            let padding = block.padding + usize::from(block.heading.is_some()) + block.body_padding;
            let body = position + padding;
            let first = body.max(start);
            let last = (body + block.rows()).min(start + height);
            // A block a card shows closed has no body rows to take: the rows of its card
            // are still reported, so a copy leaves them out. Inset bodies keep gutters
            // and decorative borders out of the selection via content_x.
            if first <= last {
                blocks.push(BlockRows {
                    block: region.y..region.y.saturating_add(region.height),
                    body: area.y + (first - start) as u16..area.y + (last - start) as u16,
                    first: first - body,
                    content_x: (block.body_inset > 0)
                        .then(|| area.x.saturating_add(HORIZONTAL_PADDING + block.body_inset)),
                    source: block.source.clone(),
                });
            }
        }
        (wraps, blocks)
    }
}

/// The conversation area, the rows the status band may hand back once it goes
/// away, and input/menu reservations whose resizing must not create blank slack.
#[derive(Clone, Copy)]
pub(super) struct Viewport {
    pub(super) area: Rect,
    pub(super) band_rows: u16,
    pub(super) menu_rows: u16,
    pub(super) input_rows: u16,
}

#[cfg(test)]
impl Viewport {
    fn new(area: Rect, band_rows: u16, menu_rows: u16) -> Self {
        Self {
            area,
            band_rows,
            menu_rows,
            input_rows: 0,
        }
    }
}

/// Most rows the conversation may rest above the viewport bottom. Its last row stays on
/// screen, and a conversation shorter than the viewport already shows its tail.
fn resting_limit(height: usize, total: usize) -> usize {
    if total >= height {
        height.saturating_sub(1)
    } else {
        height - total
    }
}

fn visible_item(item: &ConversationItem) -> bool {
    item.kind != ItemKind::Notice
        || !matches!(
            item.status.as_deref(),
            Some("creatingWorktree" | "worktreeCreated")
        )
}

#[cfg(test)]
fn display_items<'a>(
    items: &'a [ConversationItem],
    diagnostics: &'a [LocalMessage],
    transient: impl IntoIterator<Item = &'a LocalMessage>,
) -> Vec<&'a ConversationItem> {
    display_items_with_offset(items, diagnostics, transient, 0).0
}

/// Merge temporary UI messages for rendering only, without mutating the core snapshot.
fn display_items_with_offset<'a>(
    items: &'a [ConversationItem],
    diagnostics: &'a [LocalMessage],
    transient: impl IntoIterator<Item = &'a LocalMessage>,
    item_from: usize,
) -> (Vec<&'a ConversationItem>, usize) {
    let mut messages: Vec<_> = diagnostics.iter().chain(transient).collect();
    messages.sort_by_key(|message| message.after);
    let clamped_from = item_from.min(items.len());
    let mut display = Vec::with_capacity(items.len() + messages.len());
    let mut start = 0;
    let mut display_from = None;
    for message in messages {
        let end = message.after.min(items.len());
        if display_from.is_none() && end >= clamped_from {
            display.extend(
                items[start..clamped_from]
                    .iter()
                    .filter(|i| visible_item(i)),
            );
            display_from = Some(display.len());
            start = clamped_from;
        }
        display.extend(items[start..end].iter().filter(|i| visible_item(i)));
        if visible_item(&message.item) {
            display.push(&message.item);
        }
        start = end;
    }
    if display_from.is_none() {
        display.extend(
            items[start..clamped_from]
                .iter()
                .filter(|i| visible_item(i)),
        );
        display_from = Some(display.len());
        start = clamped_from;
    }
    display.extend(items[start..].iter().filter(|i| visible_item(i)));
    (display, display_from.unwrap_or(0))
}
