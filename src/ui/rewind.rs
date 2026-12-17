//! Rewind: pick one of the session's sent messages and roll the conversation
//! record back to before it. Also owns the double-Esc gesture that opens the
//! picker, which defers the lone-Esc abort so the pair never interrupts.
use super::{App, Command, Screen, candidate_menu::CandidateMenu};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{Frame, layout::Rect, text::Line, widgets::Paragraph};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// Two presses inside this window open the picker. A lone press arms the
/// generation abort for the same window, so pressing Esc twice never
/// interrupts the conversation.
pub(super) const TAP_WINDOW: Duration = Duration::from_millis(300);
/// Key auto-repeat arrives much faster than a deliberate second press.
const REPEAT_GAP: Duration = Duration::from_millis(60);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Tap {
    Single,
    Double,
}

/// Esc press tracking shared by the abort and the rewind gesture.
#[derive(Default)]
pub(super) struct EscTap {
    last: Option<Instant>,
    abort: Option<Instant>,
}

impl EscTap {
    pub(super) fn press(&mut self, now: Instant, busy: bool) -> Tap {
        if let Some(last) = self.last {
            let gap = now.saturating_duration_since(last);
            if gap < REPEAT_GAP {
                // Auto-repeat of one held key: extend the chain so the repeats
                // can never accumulate into a double press.
                self.last = Some(now);
                return Tap::Single;
            }
            if gap < TAP_WINDOW {
                self.last = None;
                self.abort = None;
                return Tap::Double;
            }
        }
        self.last = Some(now);
        if busy && self.abort.is_none() {
            self.abort = Some(now);
        }
        Tap::Single
    }

    /// The operation ended or was replaced. Keep the double-tap gesture, but
    /// never let its deferred abort interrupt the next operation.
    pub(super) fn disarm_abort(&mut self) {
        self.abort = None;
    }

    /// True when a lone press's abort is due, now that no second press came.
    pub(super) fn tick(&mut self, now: Instant) -> bool {
        let mut due = false;
        if self
            .abort
            .is_some_and(|at| now.saturating_duration_since(at) >= TAP_WINDOW)
        {
            self.abort = None;
            due = true;
        }
        if self
            .last
            .is_some_and(|at| now.saturating_duration_since(at) >= TAP_WINDOW)
        {
            self.last = None;
        }
        due
    }
}

/// One rewind target: a user message as the transcript shows it.
struct Entry {
    /// Position among user messages; the rewind request argument.
    index: usize,
    /// The message as it would refill the input box.
    text: String,
    images: Vec<crate::protocol::UserImage>,
    preview: String,
}

pub(super) struct Menu {
    /// Transcript order: oldest first, newest last, so the list reads the way
    /// the conversation is written. The selection starts on the newest message,
    /// the usual rewind target, which sits on the bottom row.
    entries: Vec<Entry>,
    selected: usize,
    /// First visible entry; paging moves the viewport as well as the selection.
    scroll: usize,
    /// Entry rows last drawn; paging adapts to the terminal height.
    rows: usize,
}

impl Menu {
    fn new(items: &[crate::protocol::ConversationItem]) -> Option<Self> {
        use crate::protocol::ItemKind;
        let entries: Vec<Entry> = items
            .iter()
            .filter(|item| item.kind == ItemKind::User)
            .enumerate()
            .map(|(index, item)| Entry {
                index,
                preview: super::markdown::sanitize(
                    &item.text.split_whitespace().collect::<Vec<_>>().join(" "),
                ),
                text: item.text.clone(),
                images: item.images.clone(),
            })
            .collect();
        let count = entries.len();
        (count > 0).then(|| Self {
            entries,
            selected: count - 1,
            scroll: 0,
            rows: 0,
        })
    }
}

/// Open the picker over the conversation. Refused while the conversation
/// cannot rewind right now: nothing sent yet, or input and screens in use.
pub(super) fn open(app: &mut App) -> bool {
    if !matches!(app.screen, Screen::Conversation)
        || app.input_pending()
        || app.worktree_creation().is_some()
        || app.queue.expanded
        || app.queue.editing.is_some()
    {
        return false;
    }
    let Some(menu) = Menu::new(&app.state.items) else {
        app.show_notice("No sent messages to rewind", Instant::now());
        return false;
    };
    app.rewind = Some(menu);
    app.slash = super::slash::Menu::default();
    app.input_history.reset();
    true
}

/// Returns true while the picker consumes the key; it is modal.
pub(super) fn handle(app: &mut App, key: KeyEvent, commands: &mpsc::Sender<Command>) -> bool {
    if app.rewind.is_none() {
        return false;
    }
    match key.code {
        KeyCode::Esc => {
            app.rewind = None;
            return true;
        }
        KeyCode::Enter => {
            select(app, commands);
            return true;
        }
        _ => {}
    }
    if key.modifiers.is_empty()
        && let Some(menu) = app.rewind.as_mut()
    {
        let count = menu.entries.len();
        match key.code {
            KeyCode::Up => menu.selected = (menu.selected + count - 1) % count,
            KeyCode::Down => menu.selected = (menu.selected + 1) % count,
            KeyCode::PageUp | KeyCode::PageDown => {
                let (selected, scroll) = super::paging::page(
                    menu.selected,
                    menu.scroll,
                    menu.rows,
                    count,
                    key.code == KeyCode::PageDown,
                );
                menu.selected = selected;
                menu.scroll = scroll;
            }
            // Typing must not refill the hidden draft the picker replaces.
            _ => {}
        }
    }
    true
}

fn select(app: &mut App, commands: &mpsc::Sender<Command>) {
    let Some(menu) = app.rewind.take() else {
        return;
    };
    let entry = &menu.entries[menu.selected.min(menu.entries.len() - 1)];
    let text = entry.text.clone();
    let images = entry.images.clone();
    let index = entry.index;
    // Restore plain text so even long text-only messages remain directly editable.
    app.editor = super::input::draft();
    if images.is_empty() {
        app.editor.insert_str(&text);
    } else {
        let text = super::paste::normalize_newlines(&text);
        if super::pastes::restore_message(
            &mut app.editor,
            &mut app.pastes,
            &text,
            &images,
            &app.images_dir,
        ) {
            app.show_notice("Image file missing", Instant::now());
        }
    }
    app.slash = super::slash::Menu::default();
    app.scroll_from_bottom = 0;
    app.send(commands, Command::Rewind { index });
}

fn visible(app: &App) -> bool {
    matches!(app.screen, Screen::Conversation) && !app.input_pending()
}

/// Bottom-anchored inside the region, with the same ten-entry height cap as
/// the `@` file menu. Short terminals further shrink the viewport.
pub(super) fn popup(app: &App) -> Rect {
    if app.rewind.is_none() || !visible(app) {
        return Rect::default();
    }
    let entries = app.rewind.as_ref().map_or(0, |menu| menu.entries.len());
    let height = CandidateMenu::height(entries).min(app.menu_region.height);
    Rect::new(
        app.menu_region.x,
        app.menu_region.bottom().saturating_sub(height),
        app.menu_region.width,
        height,
    )
}

impl Menu {
    pub(super) fn draw(&mut self, frame: &mut Frame, area: Rect) {
        if area.is_empty() {
            return;
        }
        let chrome = CandidateMenu::draw(frame, area);
        let rows = usize::from(chrome.rows.height);
        self.rows = rows;
        self.scroll = super::paging::follow(self.selected, self.scroll, rows, self.entries.len());
        let offset = self.scroll;
        for (index, entry) in self.entries.iter().enumerate().skip(offset).take(rows) {
            let Some(row) = chrome.row(frame, index - offset, index == self.selected) else {
                continue;
            };
            frame.render_widget(
                Paragraph::new(Line::styled(
                    super::slash::fit_detail(&entry.preview, usize::from(row.content.width), None),
                    row.primary,
                )),
                row.content,
            );
        }
    }
}
