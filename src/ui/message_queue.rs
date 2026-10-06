use super::{App, Command, HORIZONTAL_PADDING, pastes::Draft, theme::Theme};
use ratatui::{
    Frame,
    layout::{Margin, Rect},
    style::Color,
    text::{Line, Span},
    widgets::Paragraph,
};
use std::collections::VecDeque;
use tokio::sync::mpsc;

/// Session-local drafts. In-flight submissions remain recoverable until acknowledged.
#[derive(Default)]
pub(super) struct MessageQueue {
    pub(super) messages: VecDeque<Draft>,
    pub(super) expanded: bool,
    in_flight: Option<Draft>,
    paused: bool,
}

impl MessageQueue {
    pub(super) fn accepted(&mut self) {
        self.in_flight = None;
    }

    pub(super) fn failed(&mut self) {
        if let Some(draft) = self.in_flight.take() {
            self.messages.push_front(draft);
        }
        self.paused = true;
    }

    pub(super) fn height(&self) -> u16 {
        if self.messages.is_empty() {
            0
        } else if self.expanded {
            1 + self.messages.len().min(4) as u16
        } else {
            1
        }
    }

    fn lines(&self, width: u16) -> Vec<Line<'static>> {
        let cyan = Theme::text().fg(Color::Cyan);
        let count = self.messages.len();
        if count == 0 {
            return vec![];
        }
        let heading = |mut label: String, style| {
            // Labels contain ASCII only, so byte length matches terminal columns.
            let width = usize::from(width);
            if label.len() < width {
                label.push(' ');
                label.push_str(&"-".repeat(width - label.len()));
            }
            label.truncate(width);
            Line::styled(label, style)
        };
        if !self.expanded {
            return vec![Line::styled(format!("[+] {count} messages queued"), cyan)];
        }
        let indented =
            |text: String, style| Line::from(vec![Span::raw("    "), Span::styled(text, style)]);
        let message = |index: usize| {
            // Newlines, tabs and terminal controls must never add rows or escape the preview.
            let text = self.messages[index].expanded_text();
            let preview = text.split_whitespace().collect::<Vec<_>>().join(" ");
            indented(
                super::slash::fit_detail(
                    &format!("{}. {}", index + 1, super::markdown::sanitize(&preview)),
                    usize::from(width.saturating_sub(4)),
                    None,
                ),
                if index == 0 { cyan } else { Theme::text() },
            )
        };
        let mut lines = vec![heading("[-]".into(), Theme::muted())];
        if count <= 4 {
            lines.extend((0..count).map(message));
        } else {
            lines.extend([
                message(0),
                message(1),
                indented(
                    format!("⋮  {} more", count - 3),
                    Theme::text().fg(Color::Gray),
                ),
                message(count - 1),
            ]);
        }
        lines
    }

    pub(super) fn draw(&self, frame: &mut Frame, area: Rect) {
        let content = area.inner(Margin::new(HORIZONTAL_PADDING, 0));
        frame.render_widget(
            Paragraph::new(self.lines(content.width)).style(Theme::text()),
            content,
        );
    }
}

impl App {
    pub(super) fn enqueue_input(&mut self) {
        if self.input_pending() || self.editor.expanded_text().trim().is_empty() {
            return;
        }
        self.queue
            .messages
            .push_back(std::mem::replace(&mut self.editor, super::input::draft()));
        self.queue.paused = false;
        self.input_history.reset();
        self.slash = super::slash::Menu::default();
    }

    pub(super) fn restore_last_queued(&mut self) {
        if self.input_pending() {
            return;
        }
        if let Some(draft) = self.queue.messages.pop_back() {
            self.editor = draft;
            self.input_history.reset();
            self.slash = super::slash::Menu::default();
        }
    }

    pub(super) fn send_first_queued(&mut self, commands: &mpsc::Sender<Command>, steer: bool) {
        if self.input_pending() || self.queue.in_flight.is_some() {
            return;
        }
        let Some(draft) = self.queue.messages.front() else {
            return;
        };
        let command = Command::QueuedPrompt {
            text: draft.expanded_text(),
            steer,
        };
        if self.send(commands, command) {
            self.queue.in_flight = self.queue.messages.pop_front();
            self.queue.paused = false;
            self.pending_prompt = true;
            self.scroll_from_bottom = 0;
        } else {
            self.queue.paused = true;
        }
    }

    pub(super) fn drain_queue(&mut self, commands: &mpsc::Sender<Command>) {
        if !self.busy() && !self.queue.paused && self.state.permission_request.is_none() {
            self.send_first_queued(commands, false);
        }
    }
}
