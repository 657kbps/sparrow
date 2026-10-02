use super::{HORIZONTAL_PADDING, message::MessageBlock, message_view::MessageView, thinking};
use crate::protocol::{AgentState, ItemKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
};
use std::collections::HashSet;

#[derive(Default)]
pub(super) struct TranscriptCache {
    session: String,
    blocks: Vec<MessageBlock>,
    total: usize,
    viewport: usize,
    width: u16,
    limits: Option<(u16, u16)>,
    expanded: HashSet<usize>,
    thinking_regions: Vec<(Rect, usize)>,
}

impl TranscriptCache {
    pub fn update(&mut self, state: &AgentState, area: Rect, scroll: &mut usize) {
        let same = self.session == state.session_id;
        if !same {
            self.blocks.clear();
            self.expanded.clear();
            self.thinking_regions.clear();
            *scroll = 0;
        }
        self.expanded.retain(|index| {
            state
                .items
                .get(*index)
                .is_some_and(|item| item.kind == ItemKind::Thinking)
        });
        let width = area.width.saturating_sub(HORIZONTAL_PADDING * 2).max(1);
        let limits = (state.ui.thinking_max_lines, state.ui.tool_max_lines);
        self.update_blocks(state, width, limits, super::display::now_ms());
        let total = self.blocks.iter().map(MessageBlock::height).sum::<usize>();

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

    fn update_blocks(&mut self, state: &AgentState, width: u16, limits: (u16, u16), now: u64) {
        for (index, item) in state.items.iter().enumerate() {
            let second = item
                .started_at
                .filter(|_| {
                    item.status.as_deref() == Some("running") && item.kind != ItemKind::Thinking
                })
                .map(|start| now.saturating_sub(start) / 1000);
            let expanded = self.expanded.contains(&index);
            let changed = self.blocks.get(index).is_none_or(|block| {
                block.item != *item
                    || block.width != width
                    || block.second != second
                    || block.expanded != expanded
            }) || self.limits != Some(limits);
            if changed {
                let block = MessageBlock::new(item, width, &state.ui, second, expanded, now);
                if index < self.blocks.len() {
                    self.blocks[index] = block;
                } else {
                    self.blocks.push(block);
                }
            } else if let Some(block) = self.blocks.get_mut(index)
                && item.kind == ItemKind::Thinking
            {
                block.heading = Some(thinking::heading(item, expanded, now));
            }
        }
        self.blocks.truncate(state.items.len());
    }

    pub fn toggle_thinking(&mut self, position: Position) {
        if let Some((_, index)) = self
            .thinking_regions
            .iter()
            .find(|(area, _)| area.contains(position))
            && !self.expanded.remove(index)
        {
            self.expanded.insert(*index);
        }
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect, scroll: usize) {
        self.thinking_regions.clear();
        let start = self
            .total
            .saturating_sub(scroll)
            .saturating_sub(usize::from(area.height));
        let mut position = 0;
        for (index, block) in self.blocks.iter_mut().enumerate() {
            if let Some(view) = MessageView::new(area, start, position, block.height())
                && let Some(region) = view.draw(frame, block)
            {
                self.thinking_regions.push((region, index));
            }
            position += block.height();
        }
    }
}
