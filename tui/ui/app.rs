use super::{Action, Command, Update, input::editor, render::TranscriptCache};
use crate::protocol::{AgentState, ConversationItem, ItemKind, SessionSummary};
use crossterm::event::{Event, KeyEventKind};
use ratatui::layout::Rect;
use ratatui_textarea::TextArea;
use tokio::sync::mpsc;

pub enum Screen {
    Conversation,
    Help {
        scroll: u16,
    },
    Sessions {
        entries: Vec<SessionSummary>,
        selected: usize,
        loading: bool,
    },
}

/// TUI-only diagnostics, anchored after the items visible when the error occurred.
/// These never enter AgentState or any RPC request.
pub(super) struct Diagnostic {
    pub after: usize,
    pub item: ConversationItem,
}

struct Notice {
    text: &'static str,
    until: std::time::Instant,
}

pub struct App {
    pub state: AgentState,
    pub editor: TextArea<'static>,
    pub scroll_from_bottom: usize,
    pub(super) diagnostics: Vec<Diagnostic>,
    connection_error: Option<String>,
    pub pending_prompt: bool,
    pending_reset: bool,
    pub screen: Screen,
    pub message_area: Rect,
    pub(super) cache: TranscriptCache,
    pub selection: super::selection::Selection,
    pub clipboard: Option<String>,
    pub(super) clipboard_paste_pending: bool,
    notice: Option<Notice>,
}

impl App {
    pub fn new(state: AgentState) -> Self {
        let initial_error = state.error.clone();
        let mut app = Self {
            state,
            editor: editor(),
            scroll_from_bottom: 0,
            diagnostics: Vec::new(),
            connection_error: None,
            pending_prompt: false,
            pending_reset: false,
            screen: Screen::Conversation,
            message_area: Rect::default(),
            cache: TranscriptCache::default(),
            selection: super::selection::Selection::default(),
            clipboard: None,
            clipboard_paste_pending: false,
            notice: None,
        };
        if let Some(error) = initial_error {
            app.record_error(error);
        }
        app
    }

    pub fn update(&mut self, update: Update) {
        match update {
            Update::State(state) => {
                self.connection_error = None;
                self.set_state(state);
            }
            Update::Applied(action, state) => self.apply_action(action, state),
            Update::Sessions(entries) => self.show_sessions(entries),
            Update::Error(action, error) => self.operation_failed(action, error),
        }
    }

    fn apply_action(&mut self, action: Action, state: AgentState) {
        match action {
            Action::Prompt => {
                self.pending_prompt = false;
                self.editor = editor();
            }
            Action::Session => {
                self.pending_reset = false;
                self.editor = editor();
                self.scroll_from_bottom = 0;
                self.screen = Screen::Conversation;
            }
            _ => {}
        }
        self.set_state(state);
        self.connection_error = None;
    }

    fn show_sessions(&mut self, entries: Vec<SessionSummary>) {
        self.connection_error = None;
        if matches!(self.screen, Screen::Sessions { .. }) {
            let selected = entries
                .iter()
                .position(|entry| entry.id == self.state.session_id)
                .unwrap_or(0);
            self.screen = Screen::Sessions {
                entries,
                selected,
                loading: false,
            };
        }
    }

    fn operation_failed(&mut self, action: Option<Action>, error: String) {
        match action {
            Some(Action::Prompt) => self.pending_prompt = false,
            Some(Action::Session) => self.pending_reset = false,
            _ => {}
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
        self.record_error(error);
    }

    fn set_state(&mut self, state: AgentState) {
        let new_session = state.session_id != self.state.session_id;
        let new_error = state
            .error
            .clone()
            .filter(|error| new_session || self.state.error.as_ref() != Some(error));
        if new_session {
            self.selection.clear();
            self.diagnostics.clear();
            self.connection_error = None;
        } else {
            // A streamed/temporary item can disappear in a later snapshot.
            // Keep existing diagnostics in order, before any future items.
            for diagnostic in &mut self.diagnostics {
                diagnostic.after = diagnostic.after.min(state.items.len());
            }
        }
        self.state = state;
        self.cache.invalidate();
        if let Some(error) = new_error {
            self.record_error(error);
        }
    }

    pub fn copied(&mut self, now: std::time::Instant) {
        self.show_notice("Copied", now);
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

    pub(super) fn record_error(&mut self, error: String) {
        self.diagnostics.push(Diagnostic {
            after: self.state.items.len(),
            item: ConversationItem {
                kind: ItemKind::Notice,
                text: error,
                tool_name: None,
                command: None,
                output: None,
                status: None,
                started_at: None,
                finished_at: None,
            },
        });
        self.cache.invalidate();
        self.selection.clear();
        self.scroll_from_bottom = 0;
        self.screen = Screen::Conversation;
    }

    pub(super) fn input_pending(&self) -> bool {
        self.pending_prompt || self.pending_reset || self.clipboard_paste_pending
    }

    pub fn busy(&self) -> bool {
        self.state.busy || self.input_pending()
    }

    pub(super) fn request_clipboard_paste(&mut self) {
        if matches!(self.screen, Screen::Conversation) && !self.input_pending() {
            self.clipboard_paste_pending = true;
        }
    }

    pub(super) fn finish_clipboard_paste(&mut self, result: anyhow::Result<super::paste::Paste>) {
        self.clipboard_paste_pending = false;
        if !matches!(self.screen, Screen::Conversation) || self.input_pending() {
            return;
        }
        match result {
            Ok(super::paste::Paste::Text(text)) => {
                self.editor.insert_str(text.replace('\r', ""));
            }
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
            Event::Mouse(mouse) => super::mouse::handle(self, mouse),
            Event::Paste(text)
                if matches!(self.screen, Screen::Conversation) && !self.input_pending() =>
            {
                self.editor.insert_str(text.replace('\r', ""));
            }
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                return super::keyboard::handle(self, key, commands);
            }
            _ => {}
        }
        false
    }

    pub(super) fn request_session(&mut self, commands: &mpsc::Sender<Command>, command: Command) {
        if self.busy() {
            self.record_error("Wait for the current operation or cancel generation first.".into());
        } else if self.send(commands, command) {
            self.pending_reset = true;
        }
    }

    pub(super) fn send(&mut self, commands: &mpsc::Sender<Command>, command: Command) -> bool {
        match commands.try_send(command) {
            Ok(()) => true,
            Err(error) => {
                self.record_error(format!("Cannot send command: {error}"));
                false
            }
        }
    }
}
