use super::{
    HORIZONTAL_PADDING,
    message::MessageBlock,
    theme::{Role, Theme},
    thinking,
};
use crate::protocol::{AgentState, ItemKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    widgets::{Block, Paragraph},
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
        let now = super::display::now_ms();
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
        let end = start + usize::from(area.height);
        let mut position = 0;
        for (index, block) in self.blocks.iter_mut().enumerate() {
            let block_end = position + block.height() - 1;
            let from = position.max(start);
            let to = block_end.min(end);
            if from < to {
                let y = area.y + (from - start) as u16;
                let height = (to - from) as u16;
                frame.render_widget(
                    Block::default().style(block.style()),
                    Rect::new(area.x, y, area.width, height),
                );
                if block.heading.is_some() {
                    self.thinking_regions.push((
                        Rect::new(
                            area.x.saturating_add(HORIZONTAL_PADDING),
                            y,
                            area.width.saturating_sub(HORIZONTAL_PADDING * 2),
                            height,
                        ),
                        index,
                    ));
                }
                let heading_start = position + block.padding;
                if let Some(heading) = &block.heading
                    && heading_start >= from
                    && heading_start < to
                {
                    let row = Rect::new(
                        area.x.saturating_add(HORIZONTAL_PADDING),
                        area.y + (heading_start - start) as u16,
                        area.width.saturating_sub(HORIZONTAL_PADDING * 2),
                        1,
                    );
                    frame.render_widget(
                        Paragraph::new(heading.clone()).style(Theme::thinking()),
                        row,
                    );
                }
                let content_start = heading_start + usize::from(block.heading.is_some());
                let body_start = content_start + block.body_padding;
                if block.heading.is_some() && block.expanded {
                    let border_from = from.max(content_start);
                    let content_end = content_start + block.rows + block.body_padding * 2;
                    let border_to = to.min(content_end);
                    for offset in border_from..border_to {
                        let symbol = if offset == content_start {
                            "╷"
                        } else if offset + 1 == content_end {
                            "╵"
                        } else {
                            "│"
                        };
                        frame.render_widget(
                            Paragraph::new(symbol).style(Theme::style(Role::ThinkingBorder)),
                            Rect::new(
                                area.x.saturating_add(HORIZONTAL_PADDING),
                                area.y + (offset - start) as u16,
                                area.width.saturating_sub(HORIZONTAL_PADDING).min(1),
                                1,
                            ),
                        );
                    }
                }
                let body_from = from.max(body_start);
                let body_to = to.min(body_start + block.rows);
                if body_from < body_to {
                    let thinking = block.heading.is_some();
                    let inset =
                        HORIZONTAL_PADDING + if thinking { thinking::BODY_INSET } else { 0 };
                    let body_y = area.y + (body_from - start) as u16;
                    let body_height = (body_to - body_from) as u16;
                    block.widget = std::mem::replace(&mut block.widget, Paragraph::new(""))
                        .scroll(((body_from - body_start).min(u16::MAX as usize) as u16, 0));
                    frame.render_widget(
                        &block.widget,
                        Rect::new(
                            area.x.saturating_add(inset),
                            body_y,
                            area.width.saturating_sub(inset + HORIZONTAL_PADDING),
                            body_height,
                        ),
                    );
                }
                let footer = body_start + block.rows;
                if block.hidden > 0 && footer >= from && footer < to {
                    frame.render_widget(
                        Paragraph::new(format!("… {} lines hidden", block.hidden))
                            .style(Theme::muted()),
                        Rect::new(
                            area.x.saturating_add(HORIZONTAL_PADDING),
                            area.y + (footer - start) as u16,
                            area.width.saturating_sub(HORIZONTAL_PADDING * 2),
                            1,
                        ),
                    );
                }
            }
            position += block.height();
        }
    }
}
