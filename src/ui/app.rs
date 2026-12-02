use super::{
    Action, Command, Update,
    input::draft as editor,
    input_history::InputHistory,
    pastes::{Draft, Pastes},
    render::TranscriptCache,
    terminal_integration::Notification,
};
use crate::protocol::{AgentState, ConversationItem, ItemKind, McpStatus, SessionSummary};
use crossterm::event::{Event, KeyEventKind};
use ratatui::layout::Rect;
use std::collections::HashSet;
use tokio::sync::mpsc;

pub enum Screen {
    Conversation,
    Mcp {
        selected: usize,
        expanded: HashSet<String>,
        /// Line of the first content row visible in the list viewport.
        scroll: usize,
        /// Content rows the viewport last showed; the PageUp/PageDown step.
        rows: usize,
        /// Keep the selected server's header in view; paging parks the
        /// viewport instead, until the selection moves again.
        follow: bool,
        /// Reveal the whole selected block once, after a move or a toggle.
        reveal: bool,
    },
    Sessions {
        entries: Vec<SessionSummary>,
        selected: usize,
        loading: bool,
        /// Index of the first entry visible in the list viewport.
        scroll: usize,
        /// Session rows the viewport last showed; the PageUp/PageDown step.
        rows: usize,
    },
}

/// TUI-only messages, anchored after the core items visible when they were created.
/// These never enter AgentState or any RPC request.
pub(super) struct LocalMessage {
    pub after: usize,
    pub item: ConversationItem,
    pub worktree_preparation: bool,
}

struct Notice {
    text: &'static str,
    until: std::time::Instant,
}

pub struct App {
    pub state: AgentState,
    pub editor: Draft,
    pub(super) input_history: InputHistory,
    pub(super) queue: super::message_queue::MessageQueue,
    pub(super) tasks: super::tasks::Menu,
    pub(super) viewed_task: Option<String>,
    pub(super) task_view: Option<AgentState>,
    pub(super) main_scroll: usize,
    pub(super) view_diagnostics: Vec<LocalMessage>,
    pub(super) working: super::working::Working,
    /// Monotonic paste IDs; the editor owns the hidden content of its draft.
    pub(super) pastes: Pastes,
    pub(super) slash: super::slash::Menu,
    pub(super) mention: super::mention::Menu,
    /// Open rewind picker; modal over the conversation while set.
    pub(super) rewind: Option<super::rewind::Menu>,
    /// Double-Esc gesture state and the abort it defers.
    pub(super) esc: super::rewind::EscTap,
    /// Deadline for the second Ctrl+D press; unrelated to transient copy notices.
    pub(super) exit_until: Option<std::time::Instant>,
    pub(super) git_branch: Option<String>,
    /// Visible branch label (including parentheses), copied without its decoration.
    pub(super) branch_area: Rect,
    /// Columns of the path label hidden on the right; zero keeps the leaf visible.
    pub(super) path_scroll: usize,
    /// Largest `path_scroll` the last drawn path row allowed.
    pub(super) path_limit: usize,
    /// Screen row of the path label, for wheel and click hit testing.
    pub(super) path_area: Rect,
    /// Columns of the path row covered by the path and branch text. The blank
    /// tail of the row is not a copy target.
    pub(super) path_text_width: u16,
    pub scroll_from_bottom: usize,
    pub(super) diagnostics: Vec<LocalMessage>,
    pub(super) help: Option<LocalMessage>,
    /// Optimistic user message; never part of the authoritative core state.
    pub(super) pending_message: Option<LocalMessage>,
    /// Submitted editor draft, kept off-screen until acknowledgement or failure.
    pending_draft: Option<Draft>,
    connection_error: Option<String>,
    /// A prompt or manual compaction is waiting for its submission acknowledgement.
    pub pending_prompt: bool,
    pub(super) pending_reload: bool,
    pub(super) mcp_pending: bool,
    pub(super) permission: super::permission::Dialog,
    /// Delete confirmation over the sessions list; cleared on every screen change.
    pub(super) confirm: Option<super::confirm::Confirm>,
    pub(super) login: Option<super::login::Dialog>,
    /// Sessions removed from the list optimistically while their deletion is in
    /// flight. A catalog snapshot taken before the deletion committed still
    /// lists them; filtering keeps them from briefly reappearing.
    pub(super) pending_delete: HashSet<String>,
    pending_reset: bool,
    pub screen: Screen,
    pub message_area: Rect,
    /// Region the slash candidate popup may cover: the transcript plus the
    /// working band, ending at the input panel. The popup overlays the band on
    /// its own layer instead of stacking above it.
    pub(super) menu_region: Rect,
    pub(super) cache: TranscriptCache,
    pub selection: super::selection::Selection,
    pub clipboard: Option<String>,
    clipboard_copy_pending: bool,
    pub(super) clipboard_paste_pending: bool,
    notice: Option<Notice>,
    pub(super) notifications: Vec<Notification>,
}

impl App {
    pub fn new(state: AgentState) -> Self {
        let initial_error = state.error.clone();
        let mut app = Self {
            state,
            editor: editor(),
            input_history: InputHistory::default(),
            queue: super::message_queue::MessageQueue::default(),
            tasks: super::tasks::Menu::default(),
            viewed_task: None,
            task_view: None,
            main_scroll: 0,
            view_diagnostics: Vec::new(),
            working: super::working::Working::default(),
            pastes: Pastes::default(),
            slash: super::slash::Menu::default(),
            mention: super::mention::Menu::default(),
            rewind: None,
            esc: super::rewind::EscTap::default(),
            exit_until: None,
            git_branch: None,
            branch_area: Rect::default(),
            path_scroll: 0,
            path_limit: 0,
            path_area: Rect::default(),
            path_text_width: 0,
            scroll_from_bottom: 0,
            diagnostics: Vec::new(),
            help: None,
            pending_message: None,
            pending_draft: None,
            connection_error: None,
            pending_prompt: false,
            pending_reload: false,
            mcp_pending: false,
            permission: super::permission::Dialog::default(),
            confirm: None,
            login: None,
            pending_delete: HashSet::new(),
            pending_reset: false,
            screen: Screen::Conversation,
            message_area: Rect::default(),
            menu_region: Rect::default(),
            cache: TranscriptCache::default(),
            selection: super::selection::Selection::default(),
            clipboard: None,
            clipboard_copy_pending: false,
            clipboard_paste_pending: false,
            notice: None,
            notifications: Vec::new(),
        };
        if let Some(input) = app.state.restored_input.clone() {
            app.insert_paste(&input);
        }
        if let Some(request) = &app.state.permission_request {
            app.notifications.push(Notification::permission(request));
        }
        if let Some(error) = initial_error {
            app.record_error(error);
        }
        if app.state.busy {
            app.working.begin(super::display::now_ms());
        }
        app
    }

    pub fn update(&mut self, update: Update) {
        match update {
            Update::Login(id, event) => {
                if self.login.as_ref().is_some_and(|dialog| dialog.id == id) {
                    super::login::update(self, event);
                }
            }
            Update::State(state) => {
                self.connection_error = None;
                self.set_state(state, None);
            }
            Update::TaskView { id, state } => {
                if self.viewed_task.as_deref() == Some(&id) {
                    if let Some(state) = state {
                        let error = state.error.clone().filter(|error| {
                            self.task_view.as_ref().and_then(|view| view.error.as_ref())
                                != Some(error)
                        });
                        self.task_view = Some(*state);
                        self.cache.invalidate();
                        if let Some(error) = error {
                            self.record_error(error);
                        }
                    } else {
                        self.return_to_main();
                    }
                }
            }
            Update::Applied(action, state) => self.apply_action(action, state),
            Update::Sessions(entries) => self.show_sessions(entries),
            Update::Error(action, error) => self.operation_failed(action, error),
        }
    }

    fn apply_action(&mut self, action: Action, state: AgentState) {
        if matches!(
            action,
            Action::Prompt
                | Action::QueuedPrompt
                | Action::Compact
                | Action::Reload
                | Action::Rewind
                | Action::Session
        ) {
            self.slash = super::slash::Menu::default();
            self.mention = super::mention::Menu::default();
        }
        match action {
            Action::Prompt | Action::Compact => {
                self.pending_prompt = false;
                self.pending_draft = None;
                self.editor = editor();
                self.input_history.reset();
            }
            Action::QueuedPrompt => {
                self.pending_prompt = false;
                self.queue.accepted();
            }
            Action::Reload => {
                self.pending_reload = false;
                self.editor = editor();
                self.input_history.reset();
                self.show_notice("Configuration reloaded", std::time::Instant::now());
            }
            Action::Rewind => {
                self.pending_draft = None;
                // The chosen message already refilled the input box.
                self.rewind = None;
                self.input_history.reset();
                self.scroll_from_bottom = 0;
            }
            Action::Mcp => self.mcp_pending = false,
            Action::Session => {
                if self.viewed_task.is_some() {
                    self.return_to_main();
                }
                self.pending_reset = false;
                self.pending_draft = None;
                self.confirm = None;
                self.queue = super::message_queue::MessageQueue::default();
                self.editor = editor();
                self.input_history.reset();
                self.scroll_from_bottom = 0;
                self.screen = Screen::Conversation;
            }
            _ => {}
        }
        self.set_state(state, Some(action));
        self.connection_error = None;
    }

    fn show_sessions(&mut self, entries: Vec<SessionSummary>) {
        self.connection_error = None;
        // Once a snapshot omits a pending deletion, the removal is committed:
        // stop filtering the id so later listings stay authoritative.
        self.pending_delete
            .retain(|id| entries.iter().any(|entry| &entry.id == id));
        let entries: Vec<SessionSummary> = entries
            .into_iter()
            .filter(|entry| !self.pending_delete.contains(&entry.id))
            .collect();
        if let Screen::Sessions {
            entries: previous,
            selected,
            loading,
            scroll,
            rows,
        } = &self.screen
        {
            let preferred = if *loading {
                None
            } else {
                previous.get(*selected).map(|entry| &entry.id)
            }
            .unwrap_or(&self.state.session_id);
            let selected = entries
                .iter()
                .position(|entry| &entry.id == preferred)
                .unwrap_or(0);
            let scroll = *scroll;
            let rows = *rows;
            self.screen = Screen::Sessions {
                entries,
                selected,
                loading: false,
                scroll,
                rows,
            };
        }
    }

    fn operation_failed(&mut self, action: Option<Action>, error: String) {
        let in_view = match action {
            None
            | Some(
                Action::Prompt
                | Action::QueuedPrompt
                | Action::Compact
                | Action::Reload
                | Action::Rewind
                | Action::Session,
            ) => false,
            _ => self.viewed_task.is_some(),
        };
        match action {
            Some(Action::Prompt | Action::Compact) => {
                self.pending_prompt = false;
                if let Some(draft) = self.pending_draft.take() {
                    self.editor = draft;
                }
                // A rejected submission must not hand the queue to the next message.
                self.queue.pause();
                if action == Some(Action::Prompt) && !self.queue.messages.is_empty() {
                    self.queue.hold();
                }
            }
            Some(Action::QueuedPrompt) => {
                self.pending_prompt = false;
                self.queue.failed();
                if !self.queue.messages.is_empty() {
                    self.queue.hold();
                }
            }
            Some(Action::Session) => self.pending_reset = false,
            Some(Action::Reload) => self.pending_reload = false,
            Some(Action::Permission) => {
                self.permission.pending = false;
                self.selection.clear();
            }
            Some(Action::Mcp) => self.mcp_pending = false,
            _ => {}
        }
        if matches!(action, Some(Action::Prompt | Action::QueuedPrompt)) {
            self.pending_message = None;
            self.cache.invalidate();
        }
        if let Screen::Sessions { loading, .. } = &mut self.screen {
            *loading = false;
        }
        if action.is_none() {
            if self.connection_error.as_ref() == Some(&error) {
                return;
            }
            self.connection_error = Some(error.clone());
        }
        let worktree_submission = action == Some(Action::Prompt)
            && self.editor.lines().first().is_some_and(|line| {
                line.strip_prefix("/worktree")
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
            });
        self.record_scoped_error(error, in_view);
        if worktree_submission {
            self.diagnostics.last_mut().unwrap().worktree_preparation = true;
        }
    }

    fn set_state(&mut self, mut state: AgentState, action: Option<Action>) {
        let Some((from, old_tail)) = self.apply_timeline_patch(&mut state) else {
            return;
        };
        let diff = StateDiff::compute(&self.state, &state, from, old_tail.as_deref(), action);
        let mut full_invalidate = diff.full_patch_reset;
        if self.reconcile_turn_and_notifications(&state, action, &diff) {
            full_invalidate = true;
        }
        self.sync_mcp_screen(&state);
        let new_error = state.error.clone().filter(|error| {
            diff.new_session || diff.prompt_accepted || self.state.error.as_ref() != Some(error)
        });
        if diff.new_session {
            self.reset_session_ui_state();
        } else if self.reconcile_local_anchors(&state, action, &diff) {
            full_invalidate = true;
        }
        if self.state.cwd != state.cwd {
            self.git_branch = None;
            self.path_scroll = 0;
        }
        self.sync_restored_input(&state, action, &diff);
        self.working.observe_from(
            self.state.busy,
            old_tail.as_deref().unwrap_or(self.state.items.as_slice()),
            &state,
            from,
            super::display::now_ms(),
        );
        self.state = state;
        if diff.new_session || full_invalidate {
            self.cache.invalidate();
        } else {
            self.cache.invalidate_from(from);
        }
        if let Some(error) = new_error {
            self.record_scoped_error(error, false);
        }
    }

    fn apply_timeline_patch(
        &mut self,
        state: &mut AgentState,
    ) -> Option<(usize, Option<Vec<ConversationItem>>)> {
        let Some(from) = state.items_patch_from.take() else {
            return Some((0, None));
        };
        if state.session_id != self.state.session_id || from > self.state.items.len() {
            self.state.error = Some("Timeline patch is out of sync; reload the session".into());
            return None;
        }
        // Move the unchanged prefix in O(1) without cloning historical items.
        let old_tail = self.state.items.split_off(from);
        let mut merged = std::mem::take(&mut self.state.items);
        merged.append(&mut state.items);
        state.items = merged;
        Some((from, Some(old_tail)))
    }

    fn reconcile_turn_and_notifications(
        &mut self,
        state: &AgentState,
        action: Option<Action>,
        diff: &StateDiff,
    ) -> bool {
        let mut full_invalidate = false;
        // A change notification can contain the accepted user message before the
        // explicit acknowledgement. Count user turns rather than comparing text:
        // templates may expand it, and consecutive prompts may be identical.
        if self.pending_message.is_some()
            && (diff.new_session
                || matches!(
                    action,
                    Some(Action::Prompt | Action::QueuedPrompt | Action::Session | Action::Rewind)
                )
                || diff.new_tail_users > diff.old_tail_users)
        {
            self.pending_message = None;
            full_invalidate = true;
        }
        if diff.new_session {
            self.pending_draft = None;
            self.esc = super::rewind::EscTap::default();
        } else if (self.state.busy && !state.busy)
            || matches!(action, Some(Action::Session | Action::Rewind))
            || (diff.prompt_accepted && !state.busy)
        {
            self.esc.disarm_abort();
        }
        for error in &diff.worktree_errors {
            // The core notice already supplies the transcript message.
            // Notify without adding a duplicate local diagnostic.
            self.notifications.push(Notification::error(error));
        }
        let permission_changed = state.permission_request.as_ref().map(|request| &request.id)
            != self
                .state
                .permission_request
                .as_ref()
                .map(|request| &request.id);
        if let Some(request) = &state.permission_request
            && (diff.new_session || permission_changed)
        {
            self.notifications.push(Notification::permission(request));
        }
        // The prompt acknowledgement may already be idle for a very fast response.
        // Polls alone must not interpret startup/session restoration as completion.
        let finished = !diff.new_session
            && action != Some(Action::Rewind)
            && (self.state.busy || diff.prompt_accepted)
            && !state.busy;
        let failed_notice = state.items.last().is_some_and(|item| {
            item.kind == ItemKind::Notice
                && matches!(
                    item.status.as_deref(),
                    Some("compactionError" | "worktreeError")
                )
        });
        // An error ends the turn exactly like a manual abort: queued messages
        // must wait for the user to start the next turn themselves.
        if finished && (state.error.is_some() || failed_notice) && !self.queue.messages.is_empty() {
            self.queue.hold();
        }
        if finished && state.error.is_none() && state.permission_request.is_none() && !failed_notice
        {
            self.notifications.push(Notification::completed(state));
            // A completed turn restarts automatic sending an earlier failure held.
            // Cancellation is not a completed turn: the hold survives until the
            // user sends the next message.
            if action != Some(Action::Cancel) {
                self.queue.resume();
            }
        }
        if permission_changed {
            self.permission = super::permission::Dialog::default();
            self.selection.clear();
        }
        self.tasks.sync(&self.state, state);
        if self.viewed_task.as_ref().is_some_and(|id| {
            diff.new_session || !state.background_tasks.iter().any(|task| &task.id == id)
        }) {
            self.return_to_main();
            if diff.new_session {
                self.editor = editor();
            }
        }
        full_invalidate
    }

    fn sync_mcp_screen(&mut self, state: &AgentState) {
        if state.mcp_servers != self.state.mcp_servers && matches!(self.screen, Screen::Mcp { .. })
        {
            self.selection.clear();
        }
        // `selected` indexes the list order, not the state's config order.
        let selected_server = match &self.screen {
            Screen::Mcp { selected, .. } => super::mcp::name_at(&self.state.mcp_servers, *selected),
            _ => None,
        };
        if let Screen::Mcp {
            selected, expanded, ..
        } = &mut self.screen
        {
            // The list groups servers by status, so a status change can move
            // the selected server: follow the name, not the index.
            let fallback = (*selected).min(state.mcp_servers.len().saturating_sub(1));
            *selected = selected_server
                .and_then(|name| super::mcp::position(&state.mcp_servers, &name))
                .unwrap_or(fallback);
            expanded.retain(|name| {
                state
                    .mcp_servers
                    .iter()
                    .any(|server| &server.name == name && server.status != McpStatus::Disabled)
            });
        }
    }

    fn reset_session_ui_state(&mut self) {
        self.tasks = super::tasks::Menu::default();
        self.queue = super::message_queue::MessageQueue::default();
        self.slash = super::slash::Menu::default();
        self.mention = super::mention::Menu::default();
        self.rewind = None;
        self.input_history.reset();
        self.mcp_pending = false;
        self.confirm = None;
        if matches!(self.screen, Screen::Mcp { .. }) {
            self.screen = Screen::Conversation;
        }
        self.selection.clear();
        self.diagnostics.clear();
        self.help = None;
        self.connection_error = None;
        self.working.begin(super::display::now_ms());
    }

    fn reconcile_local_anchors(
        &mut self,
        state: &AgentState,
        action: Option<Action>,
        diff: &StateDiff,
    ) -> bool {
        let mut full_invalidate = false;
        if let Some(created_index) = diff.worktree_created {
            full_invalidate = true;
            // Remove preparation messages at the current boundary, but
            // keep diagnostics from established conversation turns (even
            // errors anchored after the last reply).
            let boundary = diff.old_worktree_boundary;
            self.diagnostics.retain(|message| {
                message.after < boundary || (boundary > 0 && !message.worktree_preparation)
            });
            if self.help.as_ref().is_some_and(|message| {
                message.after >= boundary && (boundary == 0 || message.worktree_preparation)
            }) {
                self.help = None;
            }
            for message in self.diagnostics.iter_mut().chain(self.help.iter_mut()) {
                if message.after >= boundary {
                    message.after = created_index;
                }
            }
            self.selection.clear();
            self.scroll_from_bottom = 0;
        }
        if action == Some(Action::Rewind) || diff.new_tail_users < diff.old_tail_users {
            full_invalidate = true;
            // Rewinding truncates the conversation: local errors anchored
            // behind the new end described the turns that were removed. An
            // anchor at the boundary stays, as the core keeps its own notices
            // at the cut until the selected message returns.
            let kept = state.items.len();
            self.diagnostics.retain(|message| message.after <= kept);
            if self
                .help
                .as_ref()
                .is_some_and(|message| message.after > kept)
            {
                self.help = None;
            }
        }
        // A streamed/temporary item can disappear in a later snapshot.
        // Keep existing diagnostics in order, before any future items.
        for message in self.diagnostics.iter_mut().chain(self.help.iter_mut()) {
            if message.after > state.items.len() {
                message.after = state.items.len();
                full_invalidate = true;
            }
        }
        full_invalidate
    }

    fn sync_restored_input(
        &mut self,
        state: &AgentState,
        action: Option<Action>,
        diff: &StateDiff,
    ) {
        if (diff.new_session
            || action == Some(Action::Session)
            || matches!(action, Some(Action::Prompt | Action::Compact))
            || (action != Some(Action::QueuedPrompt)
                && state.restored_input != self.state.restored_input))
            && let Some(input) = &state.restored_input
        {
            self.editor = editor();
            self.insert_paste(input);
        }
    }

    pub fn copied(&mut self, now: std::time::Instant) {
        if self.clipboard_copy_pending {
            self.clipboard_copy_pending = false;
            self.slash = super::slash::Menu::default();
            self.mention = super::mention::Menu::default();
            self.editor = editor();
            self.input_history.reset();
        }
        self.show_notice("Copied", now);
    }

    pub(super) fn request_input_copy(&mut self) {
        if !matches!(self.screen, Screen::Conversation) || self.input_pending() {
            return;
        }
        let text = self.editor.expanded_text();
        if !text.is_empty() {
            self.clipboard = Some(text);
            self.clipboard_copy_pending = true;
        }
    }

    pub(super) fn request_output_copy(&mut self) {
        if let Some(text) =
            super::clipboard::last_completed_output(&self.conversation_state().items)
        {
            self.clipboard = Some(text);
            // As with copying input, consume the command only after a successful write.
            self.clipboard_copy_pending = true;
        } else {
            self.show_notice(
                "No completed agent output to copy",
                std::time::Instant::now(),
            );
        }
    }

    pub(super) fn finish_clipboard_copy(&mut self, result: std::io::Result<()>) {
        match result {
            Ok(()) => self.copied(std::time::Instant::now()),
            Err(error) => {
                self.clipboard_copy_pending = false;
                self.record_error(format!("Cannot copy to clipboard: {error}"));
            }
        }
    }

    pub(super) fn show_notice(&mut self, text: &'static str, now: std::time::Instant) {
        self.notice = Some(Notice {
            text,
            until: now + std::time::Duration::from_secs(1),
        });
    }

    pub(super) fn notice(&mut self, now: std::time::Instant) -> Option<&'static str> {
        if self
            .notice
            .as_ref()
            .is_some_and(|notice| now >= notice.until)
        {
            self.notice = None;
        }
        self.notice.as_ref().map(|notice| notice.text)
    }

    pub(super) fn show_help(&mut self) {
        // Refresh one temporary block instead of filling the transcript with duplicates.
        self.help = Some(LocalMessage {
            after: self.state.items.len(),
            item: super::help::item(),
            worktree_preparation: self.is_worktree_preparation(),
        });
        self.cache.invalidate();
        self.selection.clear();
        self.scroll_from_bottom = 0;
    }

    fn is_worktree_preparation(&self) -> bool {
        !self
            .state
            .items
            .iter()
            .any(|item| item.kind == ItemKind::User)
            || self.state.items.last().is_some_and(|item| {
                item.kind == ItemKind::Notice
                    && matches!(
                        item.status.as_deref(),
                        Some("creatingWorktree" | "worktreeError")
                    )
            })
    }

    pub(super) fn record_error(&mut self, error: String) {
        self.record_scoped_error(error, self.viewed_task.is_some());
    }

    fn record_scoped_error(&mut self, error: String, in_view: bool) {
        self.notifications.push(Notification::error(&error));
        // A failed deletion must not stay hidden: the next listing shows the
        // entry again.
        self.pending_delete.clear();
        let after = if in_view {
            self.conversation_state().items.len()
        } else {
            self.state.items.len()
        };
        let worktree_preparation = !in_view && self.is_worktree_preparation();
        let diagnostics = if in_view {
            &mut self.view_diagnostics
        } else {
            &mut self.diagnostics
        };
        diagnostics.push(LocalMessage {
            after,
            worktree_preparation,
            item: ConversationItem {
                kind: ItemKind::Notice,
                text: error,
                tool_name: None,
                command: None,
                output: None,
                file_preview: None,
                status: None,
                started_at: None,
                finished_at: None,
            },
        });
        self.cache.invalidate();
        self.selection.clear();
        if !in_view && self.viewed_task.is_some() {
            self.main_scroll = 0;
        } else {
            self.scroll_from_bottom = 0;
        }
        self.confirm = None;
        self.screen = Screen::Conversation;
    }

    pub(super) fn input_pending(&self) -> bool {
        self.pending_prompt
            || self.pending_reload
            || self.pending_reset
            || self.clipboard_paste_pending
            || self.clipboard_copy_pending
    }

    pub fn busy(&self) -> bool {
        self.conversation_state().busy || self.input_pending()
    }

    /// The band above the input shows the running animation, or the last abort
    /// message until the next turn or session replaces it.
    pub(super) fn working_visible(&self) -> bool {
        if self.viewed_task.is_some() {
            self.conversation_state().busy
        } else {
            self.state.busy || self.pending_prompt || self.working.is_aborted()
        }
    }

    /// Restart the animations and the switching window with a new verb at the
    /// start of a submitted turn.
    pub(super) fn begin_working(&mut self) {
        self.esc.disarm_abort();
        self.working.begin(super::display::now_ms());
    }

    /// One Esc press. A second press inside the double-tap window opens the
    /// rewind picker and never interrupts; a lone press arms the abort, which
    /// [`Self::tick`] fires once the window has passed.
    pub(super) fn escape(&mut self, now: std::time::Instant) {
        if self.esc.press(now, self.busy()) == super::rewind::Tap::Double {
            super::rewind::open(self);
        }
    }

    /// Only two distinct presses within one second request terminal shutdown.
    pub(super) fn request_exit(&mut self, now: std::time::Instant) -> bool {
        if self.exit_pending(now) {
            self.exit_until = None;
            true
        } else {
            self.exit_until = Some(now + std::time::Duration::from_secs(1));
            false
        }
    }

    pub(super) fn exit_pending(&self, now: std::time::Instant) -> bool {
        self.exit_until.is_some_and(|until| now < until)
    }

    /// Driven by the terminal redraw tick: settles deferred Esc aborts, and
    /// keeps a working status from outliving its maximum display time.
    pub(super) fn tick(&mut self, now: std::time::Instant, commands: &mpsc::Sender<Command>) {
        if self.exit_until.is_some() && !self.exit_pending(now) {
            self.exit_until = None;
            // A drag can freeze a frame containing the temporary path hint.
            // Expiration must restore the live path rather than that snapshot.
            self.selection.clear();
        }
        if self.esc.tick(now) {
            self.fire_abort(commands);
        }
        self.working.tick(super::display::now_ms(), self.state.busy);
    }

    fn fire_abort(&mut self, commands: &mpsc::Sender<Command>) {
        if !self.busy() {
            return;
        }
        // Stop only this turn. Queued messages must wait for an explicit send or
        // for the user to start the next turn themselves, so hold them before
        // the cancelled turn publishes its idle state.
        let queued = !self.queue.messages.is_empty();
        if !self.send(commands, Command::Cancel) {
            return;
        }
        if queued {
            self.queue.hold();
        }
        if self.worktree_creation().is_none() && self.state.busy {
            self.working.abort();
        }
    }

    /// An empty conversation shows the wordmark until the first prompt or local message.
    pub(super) fn welcome(&self) -> bool {
        matches!(self.screen, Screen::Conversation)
            && self.state.permission_request.is_none()
            && self.viewed_task.is_none()
            && self.state.items.is_empty()
            && self.diagnostics.is_empty()
            && self.help.is_none()
            && !self.pending_prompt
            && !self.pending_reset
    }

    /// The complete real directory behind the width-limited, home-shortened path row.
    pub(super) fn full_path(&self) -> String {
        super::display::path_text(&self.state.cwd).into_owned()
    }

    pub(super) fn worktree_creation(&self) -> Option<&ConversationItem> {
        if !self.state.busy {
            return None;
        }
        self.state.items.iter().rev().find(|item| {
            item.kind == ItemKind::Notice && item.status.as_deref() == Some("creatingWorktree")
        })
    }

    pub(super) fn request_clipboard_paste(&mut self) {
        if self.login.is_none()
            && matches!(self.screen, Screen::Conversation)
            && !self.is_shell_view()
            && (!self.queue.expanded || self.queue.editing.is_some())
            && !self.input_pending()
            && self.rewind.is_none()
            && self.worktree_creation().is_none()
            && (self.state.permission_request.is_none()
                || (!self.permission.pending && self.permission.reason.is_some()))
        {
            self.clipboard_paste_pending = true;
        }
    }

    /// Insert text that came from outside the editor, collapsing a long paste into a marker.
    pub(super) fn insert_paste(&mut self, text: &str) {
        self.input_history.reset();
        self.pastes
            .insert(&mut self.editor, &super::paste::normalize_newlines(text));
    }

    pub(super) fn finish_clipboard_paste(&mut self, result: anyhow::Result<super::paste::Paste>) {
        self.clipboard_paste_pending = false;
        if self.login.is_some() {
            if let Ok(super::paste::Paste::Text(text)) = result {
                // Login never accepts pasted credentials or authorization codes.
                let _ = text;
            }
            return;
        }
        if self.state.permission_request.is_some() {
            if !self.permission.pending
                && let Some(reason) = &mut self.permission.reason
            {
                match result {
                    Ok(super::paste::Paste::Text(text)) => {
                        reason.insert_str(super::paste::normalize_newlines(&text));
                        self.permission.reason_error = false;
                    }
                    Ok(super::paste::Paste::UnsupportedImage) => {
                        self.show_notice("Unsupported image format", std::time::Instant::now());
                    }
                    Err(error) => self.record_error(format!("Cannot paste clipboard: {error:#}")),
                }
            }
            return;
        }
        if !matches!(self.screen, Screen::Conversation)
            || self.is_shell_view()
            || (self.queue.expanded && self.queue.editing.is_none())
            || self.input_pending()
            || self.rewind.is_some()
            || self.worktree_creation().is_some()
        {
            return;
        }
        match result {
            Ok(super::paste::Paste::Text(text)) => self.insert_paste(&text),
            Ok(super::paste::Paste::UnsupportedImage) => {
                self.show_notice("Unsupported image format", std::time::Instant::now());
            }
            Err(error) => self.record_error(format!("Cannot paste clipboard: {error:#}")),
        }
    }

    pub fn handle(&mut self, event: Event, commands: &mpsc::Sender<Command>) -> bool {
        if matches!(event, Event::Key(_) | Event::Paste(_) | Event::Resize(_, _)) {
            self.selection.clear();
        }
        match event {
            Event::Paste(_)
                if self.login.is_some()
                    || (self.queue.expanded && self.queue.editing.is_none()) => {}
            Event::Mouse(mouse) => super::mouse::handle(self, mouse, commands),
            Event::Paste(text)
                if self.state.permission_request.is_some() && !self.permission.pending =>
            {
                if text.is_empty() {
                    self.request_clipboard_paste();
                } else if let Some(reason) = &mut self.permission.reason {
                    reason.insert_str(super::paste::normalize_newlines(&text));
                    self.permission.reason_error = false;
                }
            }
            Event::Paste(text)
                if matches!(self.screen, Screen::Conversation)
                    && !self.is_shell_view()
                    && !self.input_pending()
                    && self.rewind.is_none()
                    && self.state.permission_request.is_none()
                    && self.worktree_creation().is_none() =>
            {
                if text.is_empty() {
                    self.request_clipboard_paste();
                } else {
                    self.insert_paste(&text);
                }
            }
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                return super::keyboard::handle(self, key, commands);
            }
            _ => {}
        }
        false
    }

    pub(super) fn request_session(&mut self, commands: &mpsc::Sender<Command>, command: Command) {
        if self.state.busy || self.input_pending() {
            self.record_error("Wait for the current operation or cancel generation first.".into());
        } else if self.send(commands, command) {
            self.pending_reset = true;
        }
    }

    pub(super) fn send(&mut self, commands: &mpsc::Sender<Command>, command: Command) -> bool {
        let submits_editor = matches!(&command, Command::Prompt(_) | Command::Steer(_));
        let text = match &command {
            Command::Prompt(text) | Command::Steer(text) | Command::QueuedPrompt { text, .. } => {
                Some(text.clone())
            }
            _ => None,
        };
        match commands.try_send(command) {
            Ok(()) => {
                if submits_editor {
                    self.pending_draft = Some(std::mem::replace(&mut self.editor, editor()));
                    self.slash = super::slash::Menu::default();
                    self.mention = super::mention::Menu::default();
                }
                if let Some(text) = text {
                    self.pending_message = Some(LocalMessage {
                        after: self.state.items.len(),
                        worktree_preparation: false,
                        item: ConversationItem {
                            kind: ItemKind::User,
                            text,
                            status: Some("pending".into()),
                            tool_name: None,
                            command: None,
                            output: None,
                            file_preview: None,
                            started_at: None,
                            finished_at: None,
                        },
                    });
                    self.cache.invalidate();
                }
                true
            }
            Err(error) => {
                self.record_error(format!("Cannot send command: {error}"));
                false
            }
        }
    }
}

struct StateDiff {
    new_session: bool,
    prompt_accepted: bool,
    full_patch_reset: bool,
    new_tail_users: usize,
    old_tail_users: usize,
    worktree_created: Option<usize>,
    worktree_errors: Vec<String>,
    old_worktree_boundary: usize,
}

impl StateDiff {
    fn compute(
        previous: &AgentState,
        next: &AgentState,
        from: usize,
        old_tail: Option<&[ConversationItem]>,
        action: Option<Action>,
    ) -> Self {
        let old_slice = old_tail.unwrap_or(previous.items.as_slice());
        let new_tail_users = next.items[from..]
            .iter()
            .filter(|item| item.kind == ItemKind::User)
            .count();
        let old_tail_users = old_slice
            .iter()
            .filter(|item| item.kind == ItemKind::User)
            .count();
        let new_session = next.session_id != previous.session_id;
        let worktree_created = next.items[from..]
            .iter()
            .enumerate()
            .find_map(|(offset, item)| {
                (!new_session
                    && item.kind == ItemKind::Notice
                    && item.status.as_deref() == Some("worktreeCreated")
                    && !next.items[..from].contains(item)
                    && !old_slice.contains(item))
                .then_some(from + offset)
            });
        let mut worktree_errors = Vec::new();
        if !new_session && action != Some(Action::Session) {
            for (offset, item) in next.items[from..].iter().enumerate() {
                if item.kind == ItemKind::Notice
                    && item.status.as_deref() == Some("worktreeError")
                    && old_slice.get(offset) != Some(item)
                {
                    worktree_errors.push(item.output.as_deref().unwrap_or(&item.text).to_owned());
                }
            }
        }
        let old_worktree_boundary = if worktree_created.is_some()
            && next.items[..from]
                .iter()
                .chain(old_slice.iter())
                .any(|item| item.kind == ItemKind::User)
        {
            old_slice
                .iter()
                .rposition(|item| item.kind != ItemKind::Notice)
                .map(|offset| from + offset + 1)
                .or_else(|| {
                    next.items[..from]
                        .iter()
                        .rposition(|item| item.kind != ItemKind::Notice)
                        .map(|index| index + 1)
                })
                .unwrap_or(0)
        } else {
            0
        };
        Self {
            new_session,
            prompt_accepted: matches!(
                action,
                Some(Action::Prompt | Action::QueuedPrompt | Action::Compact)
            ),
            full_patch_reset: old_tail.is_none(),
            new_tail_users,
            old_tail_users,
            worktree_created,
            worktree_errors,
            old_worktree_boundary,
        }
    }
}
