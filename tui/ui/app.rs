use super::{Action, Command, Update, input::editor, render::TranscriptCache};
use crate::protocol::{AgentState, SessionSummary};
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

pub struct App {
    pub state: AgentState,
    pub editor: TextArea<'static>,
    pub scroll_from_bottom: usize,
    pub notice: Option<String>,
    connection_error: Option<String>,
    pub pending_prompt: bool,
    pending_reset: bool,
    pub screen: Screen,
    pub message_area: Rect,
    pub(super) cache: TranscriptCache,
    pub selection: super::selection::Selection,
    pub clipboard: Option<String>,
    copied_until: Option<std::time::Instant>,
}

impl App {
    pub fn new(state: AgentState) -> Self {
        Self {
            state,
            editor: editor(),
            scroll_from_bottom: 0,
            notice: None,
            connection_error: None,
            pending_prompt: false,
            pending_reset: false,
            screen: Screen::Conversation,
            message_area: Rect::default(),
            cache: TranscriptCache::default(),
            selection: super::selection::Selection::default(),
            clipboard: None,
            copied_until: None,
        }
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
        self.notice = None;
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
            self.notice = None;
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
            self.connection_error = Some(error);
        } else {
            self.notice = Some(error);
        }
    }

    fn set_state(&mut self, state: AgentState) {
        if state.session_id != self.state.session_id {
            self.selection.clear();
        }
        self.state = state;
        self.cache.invalidate();
    }

    pub fn copied(&mut self, now: std::time::Instant) {
        self.copied_until = Some(now + std::time::Duration::from_secs(1));
    }

    pub fn copy_notice_visible(&mut self, now: std::time::Instant) -> bool {
        if self.copied_until.is_some_and(|until| now >= until) {
            self.copied_until = None;
        }
        self.copied_until.is_some()
    }

    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref().or(self.connection_error.as_deref())
    }

    pub(super) fn input_pending(&self) -> bool {
        self.pending_prompt || self.pending_reset
    }

    pub fn busy(&self) -> bool {
        self.state.busy || self.input_pending()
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
            self.notice = Some("Wait for the current operation or cancel generation first.".into());
        } else if self.send(commands, command) {
            self.pending_reset = true;
        }
    }

    pub(super) fn send(&mut self, commands: &mpsc::Sender<Command>, command: Command) -> bool {
        match commands.try_send(command) {
            Ok(()) => true,
            Err(error) => {
                self.notice = Some(format!("Cannot send command: {error}"));
                false
            }
        }
    }
}
