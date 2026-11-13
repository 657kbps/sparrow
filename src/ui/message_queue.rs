use super::{App, Command, candidate_menu::CandidateMenu, pastes::Draft};
use ratatui::{Frame, layout::Rect, text::Line, widgets::Paragraph};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

/// Session-local drafts. In-flight submissions remain recoverable until acknowledged.
#[derive(Default)]
pub(super) struct MessageQueue {
    pub(super) messages: VecDeque<Draft>,
    pub(super) expanded: bool,
    pub(super) selected: usize,
    pub(super) editing: Option<usize>,
    backup: Option<Draft>,
    in_flight: Option<(usize, Draft)>,
    paused: bool,
    /// Automatic sends stay stopped after a manual abort until the user either
    /// sends the next turn or explicitly dispatches the queue.
    interrupted: bool,
    pub(super) resume_at: Option<Instant>,
    pub(super) heading_area: Rect,
    pub(super) list_area: Rect,
    scroll: usize,
}

impl MessageQueue {
    pub(super) fn accepted(&mut self) {
        self.in_flight = None;
    }

    pub(super) fn failed(&mut self) {
        if let Some((index, draft)) = self.in_flight.take() {
            let index = index.min(self.messages.len());
            self.messages.insert(index, draft);
            if let Some(editing) = &mut self.editing
                && *editing >= index
            {
                *editing += 1;
            }
            if self.selected >= index {
                self.selected += 1;
            }
        }
        self.pause();
    }

    /// A rejected submission holds the queue: the next message may only leave on
    /// an explicit queue action or after a later turn completes successfully.
    pub(super) fn pause(&mut self) {
        self.paused = true;
    }

    /// Restart automatic sending: the user acted on the queue or a turn completed.
    pub(super) fn resume(&mut self) {
        self.paused = false;
    }

    /// A manual abort must not hand the queue to the next automatic turn. Only
    /// an explicit queue send or a later user-started turn may release it.
    pub(super) fn hold(&mut self) {
        self.interrupted = true;
    }

    pub(super) fn release(&mut self) {
        self.interrupted = false;
    }

    pub(super) fn interrupted(&self) -> bool {
        self.interrupted
    }

    pub(super) fn heading(&self) -> String {
        let marker = if self.expanded { "[-]" } else { "[+]" };
        let count = self.messages.len();
        let noun = if count == 1 { "message" } else { "messages" };
        format!("{marker} {count} queued {noun}")
    }

    pub(super) fn select(&mut self, delta: isize) {
        self.selected = self
            .selected
            .saturating_add_signed(delta)
            .min(self.messages.len().saturating_sub(1));
    }

    pub(super) fn click(&mut self, row: u16) {
        self.selected = (self.scroll + usize::from(row.saturating_sub(self.list_area.y)))
            .min(self.messages.len().saturating_sub(1));
    }

    pub(super) fn draw(&mut self, frame: &mut Frame, menu: &CandidateMenu) {
        self.list_area = menu.rows;
        if menu.rows.is_empty() {
            return;
        }
        self.selected = self.selected.min(self.messages.len().saturating_sub(1));
        let rows = usize::from(menu.rows.height);
        self.scroll = self.scroll.min(self.selected);
        if self.selected >= self.scroll + rows {
            self.scroll = self.selected + 1 - rows;
        }
        self.scroll = self.scroll.min(self.messages.len().saturating_sub(rows));
        for (index, draft) in self
            .messages
            .iter()
            .enumerate()
            .skip(self.scroll)
            .take(rows)
        {
            let Some(row) = menu.row(frame, index - self.scroll, index == self.selected) else {
                continue;
            };
            let preview = draft
                .expanded_text()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let label = format!("{}. {}", index + 1, super::markdown::sanitize(&preview));
            frame.render_widget(
                Paragraph::new(Line::styled(
                    super::slash::fit_detail(&label, usize::from(row.content.width), None),
                    row.primary,
                )),
                row.content,
            );
        }
    }

    fn removed(&mut self, index: usize) {
        if let Some(editing) = &mut self.editing
            && *editing > index
        {
            *editing -= 1;
        }
        if self.selected > index {
            self.selected -= 1;
        }
        self.selected = self.selected.min(self.messages.len().saturating_sub(1));
    }
}

impl App {
    pub(super) fn toggle_queue(&mut self, commands: &mpsc::Sender<Command>) {
        // The queue list and the rewind picker share the popup region.
        self.rewind = None;
        if self.queue.expanded {
            self.close_menu(commands);
        } else if self.queue.messages.is_empty() && !self.state.background_tasks.is_empty() {
            super::tasks::open_background(self);
        } else {
            self.tasks.tab = super::tasks::Tab::Queued;
            self.queue.expanded = true;
            self.slash = super::slash::Menu::default();
            self.mention = super::mention::Menu::default();
            self.selection.clear();
        }
    }

    pub(super) fn close_queue(&mut self) {
        // Closing the list exits the edit and restores the draft that was in the
        // input before editing; unsaved changes to the queued message are dropped.
        self.queue.expanded = false;
        if self.queue.editing.take().is_some() {
            self.editor = self.queue.backup.take().unwrap_or_else(super::input::draft);
        }
        self.input_history.reset();
    }

    pub(super) fn edit_queued(&mut self) {
        if self.input_pending() || self.queue.editing.is_some() {
            return;
        }
        if let Some(draft) = self.queue.messages.get(self.queue.selected).cloned() {
            self.queue.backup = Some(std::mem::replace(&mut self.editor, draft));
            self.queue.editing = Some(self.queue.selected);
            self.input_history.reset();
            self.slash = super::slash::Menu::default();
            self.mention = super::mention::Menu::default();
        }
    }

    pub(super) fn save_queued(&mut self) {
        if self.input_pending() || self.editor.expanded_text().trim().is_empty() {
            return;
        }
        if let Some(index) = self.queue.editing.take() {
            let backup = self.queue.backup.take().unwrap_or_else(super::input::draft);
            self.queue.messages[index] = std::mem::replace(&mut self.editor, backup);
            self.queue.resume_at = Some(Instant::now() + Duration::from_secs(1));
            self.queue.resume();
            self.input_history.reset();
        }
    }

    pub(super) fn enqueue_input(&mut self) {
        if self.input_pending() || self.editor.expanded_text().trim().is_empty() {
            return;
        }
        self.queue
            .messages
            .push_back(std::mem::replace(&mut self.editor, super::input::draft()));
        self.queue.resume();
        self.input_history.reset();
        self.slash = super::slash::Menu::default();
        self.mention = super::mention::Menu::default();
    }

    pub(super) fn restore_last_queued(&mut self) {
        if self.input_pending() || self.queue.editing.is_some() {
            return;
        }
        if let Some(draft) = self.queue.messages.pop_back() {
            self.queue.removed(self.queue.messages.len());
            self.editor = draft;
            self.input_history.reset();
            self.slash = super::slash::Menu::default();
            self.mention = super::mention::Menu::default();
        }
    }

    pub(super) fn send_first_queued(&mut self, commands: &mpsc::Sender<Command>, steer: bool) {
        self.send_queued(commands, 0, steer);
    }

    pub(super) fn steer_selected(&mut self, commands: &mpsc::Sender<Command>) {
        if self.queue.editing.is_none() {
            self.send_queued(commands, self.queue.selected, true);
        }
    }

    fn send_queued(&mut self, commands: &mpsc::Sender<Command>, index: usize, steer: bool) {
        if self.input_pending()
            || self.queue.in_flight.is_some()
            || self.queue.editing == Some(index)
        {
            return;
        }
        let Some(draft) = self.queue.messages.get(index) else {
            return;
        };
        let command = Command::QueuedPrompt {
            text: draft.expanded_text(),
            steer,
        };
        if self.send(commands, command) {
            self.queue.in_flight = self
                .queue
                .messages
                .remove(index)
                .map(|draft| (index, draft));
            self.queue.removed(index);
            // An explicit send is a user-started turn: the rest of the queue may
            // follow once that turn completes. The same turn's acknowledgement
            // keeps the hold from draining anything before then.
            self.queue.release();
            if self.queue.messages.is_empty() && self.tasks.tab == super::tasks::Tab::Queued {
                // An empty list is all the queue tab can show, so the menu closes
                // with it. `close_menu` is the one exit that also ends an open task
                // view, so a viewer never outlives the menu that owns its keys.
                self.close_menu(commands);
            }
            self.queue.resume();
            self.pending_prompt = true;
            self.begin_working();
            if self.viewed_task.is_none() {
                self.scroll_from_bottom = 0;
            }
        } else {
            self.queue.pause();
        }
    }

    pub(super) fn drain_queue(&mut self, commands: &mpsc::Sender<Command>) {
        if !self.state.busy && !self.input_pending()
            // A turn that failed waits for the user: its error must not hand the
            // queue to the next message automatically.
            && self.state.error.is_none()
            && self.login.is_none()
            && !self.queue.paused
            && !self.queue.interrupted()
            && self
                .queue
                .resume_at
                .is_none_or(|until| Instant::now() >= until)
        {
            self.send_first_queued(commands, false);
        }
    }
}
