use super::{Action, Command, HORIZONTAL_PADDING, Update, render::TranscriptCache, theme::Theme};
use crate::protocol::{AgentState, SessionSummary};
use crossterm::event::{Event, KeyEventKind};
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    widgets::{Block, Padding},
};
use ratatui_textarea::{TextArea, WrapMode};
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
            Update::State(state) => self.set_state(state),
            Update::Applied(action, state) => {
                if action == Action::Prompt {
                    self.pending_prompt = false;
                    self.editor = editor();
                }
                if action == Action::Session {
                    self.pending_reset = false;
                    self.editor = editor();
                    self.scroll_from_bottom = 0;
                    self.screen = Screen::Conversation;
                }
                self.set_state(state);
                self.notice = None;
            }
            Update::Sessions(entries) => {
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
            Update::Error(action, error) => {
                if action == Some(Action::Prompt) {
                    self.pending_prompt = false;
                }
                if action == Some(Action::Session) {
                    self.pending_reset = false;
                }
                if let Screen::Sessions { loading, .. } = &mut self.screen {
                    *loading = false;
                }
                self.notice = Some(error);
            }
        }
    }
    fn set_state(&mut self, state: AgentState) {
        if state.session_id != self.state.session_id {
            self.selection.clear();
        }
        self.state = state;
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
    pub fn busy(&self) -> bool {
        self.state.busy || self.pending_prompt || self.pending_reset
    }
    pub fn handle(&mut self, event: Event, commands: &mpsc::Sender<Command>) -> bool {
        if matches!(event, Event::Key(_) | Event::Paste(_) | Event::Resize(_, _)) {
            self.selection.clear();
        }
        match event {
            Event::Mouse(mouse) => super::mouse::handle(self, mouse),
            Event::Paste(text)
                if matches!(self.screen, Screen::Conversation) && !self.pending_prompt =>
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
fn editor() -> TextArea<'static> {
    let mut area = TextArea::default();
    area.set_wrap_mode(WrapMode::Glyph);
    area.set_style(Theme::panel());
    area.set_block(
        Block::default()
            .padding(Padding::horizontal(HORIZONTAL_PADDING))
            .style(Theme::panel()),
    );
    area.set_cursor_line_style(Style::default());
    area.set_cursor_style(Style::default().add_modifier(Modifier::REVERSED));
    area
}
