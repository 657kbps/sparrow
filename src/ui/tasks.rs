//! Compact, input-anchored activity picker. Queue, subagents and shell jobs
//! share the same menu chrome; inspecting a child never switches core sessions.
use super::{
    App, Command, HORIZONTAL_PADDING, Screen,
    candidate_menu::CandidateMenu,
    display, markdown,
    theme::{Role, Theme},
};
use crate::protocol::{AgentState, BackgroundTask};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Margin, Rect},
    style::{Color, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph},
};
use tokio::sync::mpsc;
use unicode_width::UnicodeWidthStr;

/// Clickable label closing the menu from the tab row's right edge.
const CLOSE_LABEL: &str = "Esc";

/// Most entry rows one tab shows at once; longer lists scroll.
const MAX_ROWS: usize = 8;
/// Rows the container spends on chrome: the tab row, one blank row above and
/// below the list, the hint row, and the half-block row that blends it downward.
const CHROME_ROWS: usize = 5;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Tab {
    #[default]
    Queued,
    Subagents,
    Shell,
}
impl Tab {
    fn index(self) -> usize {
        match self {
            Self::Queued => 0,
            Self::Subagents => 1,
            Self::Shell => 2,
        }
    }
    /// The queue tab holds drafts, not background tasks. Shell accepts either
    /// platform's name so historical transcripts do not depend on the host OS.
    fn matches_kind(self, kind: &str) -> bool {
        match self {
            Self::Subagents => kind == "agent",
            Self::Shell => kind == "bash" || kind == "pwsh",
            Self::Queued => false,
        }
    }
}
#[derive(Default)]
pub(super) struct Menu {
    pub(super) tab: Tab,
    selected: [usize; 3],
    scroll: [usize; 3],
    show_inactive: bool,
    tabs: Vec<(Tab, Rect)>,
    close: Rect,
    list: Rect,
    pub(super) region: Rect,
    /// Row the half-block row that opens the container goes on, when the layout
    /// reserved a blank one directly above it.
    pub(super) opening: Option<u16>,
}
fn entries(state: &AgentState, tab: Tab, inactive: bool) -> Vec<&BackgroundTask> {
    state
        .background_tasks
        .iter()
        .filter(|task| tab.matches_kind(&task.kind) && (inactive || task.status == "running"))
        .collect()
}
impl Menu {
    pub(super) fn sync(&mut self, old: &AgentState, new: &AgentState) {
        self.sync_filter(old, new, self.show_inactive);
    }
    fn set_inactive(&mut self, state: &AgentState, inactive: bool) {
        let previous = self.show_inactive;
        self.show_inactive = inactive;
        self.sync_filter(state, state, previous);
    }
    fn sync_filter(&mut self, old: &AgentState, new: &AgentState, old_inactive: bool) {
        for tab in [Tab::Subagents, Tab::Shell] {
            let index = tab.index();
            let old = entries(old, tab, old_inactive);
            let new = entries(new, tab, self.show_inactive);
            self.selected[index] = old
                .get(self.selected[index])
                .and_then(|old| new.iter().position(|new| new.id == old.id))
                .unwrap_or_else(|| self.selected[index].min(new.len().saturating_sub(1)));
        }
    }
}

pub(super) fn summary(app: &App) -> Option<String> {
    let queued = app.queue.messages.len();
    let background = app
        .state
        .background_tasks
        .iter()
        .filter(|task| task.status == "running")
        .count();
    let collaboration = app
        .state
        .collaboration
        .as_ref()
        .and_then(|board| board["tasks"].as_array())
        .filter(|tasks| !tasks.is_empty());
    if queued > 0 && background == 0 && collaboration.is_none() {
        return Some(app.queue.heading());
    }
    let mut parts = Vec::new();
    if queued > 0 {
        parts.push(format!(
            "{queued} queued message{}",
            if queued == 1 { "" } else { "s" }
        ));
    }
    if background > 0 {
        parts.push(format!(
            "{background} background task{}",
            if background == 1 { "" } else { "s" }
        ));
    }
    if let Some(tasks) = collaboration {
        let accepted = tasks
            .iter()
            .filter(|task| task["status"] == "accepted")
            .count();
        let blocked = tasks
            .iter()
            .filter(|task| {
                matches!(
                    task["status"].as_str(),
                    Some("blocked" | "failed" | "interrupted")
                )
            })
            .count();
        parts.push(format!(
            "{accepted}/{} accepted{}",
            tasks.len(),
            if blocked > 0 {
                format!(", {blocked} blocked")
            } else {
                String::new()
            }
        ));
    }
    (!parts.is_empty()).then(|| {
        format!(
            "{} {}",
            if app.queue.expanded { "[-]" } else { "[+]" },
            parts.join(" | ")
        )
    })
}

pub(super) fn open_background(app: &mut App) {
    app.close_queue();
    app.rewind = None;
    app.queue.expanded = true;
    let tasks = &app.state.background_tasks;
    let any = |tab: Tab| tasks.iter().any(|task| tab.matches_kind(&task.kind));
    let running = |tab: Tab| {
        tasks
            .iter()
            .any(|task| tab.matches_kind(&task.kind) && task.status == "running")
    };
    // Open the tab that has something to show, preferring work in flight over
    // finished tasks, and fall back to the queue tab when there is no task at all:
    // it is the only tab that can have content without background tasks.
    app.tasks.tab = if running(Tab::Subagents) {
        Tab::Subagents
    } else if running(Tab::Shell) {
        Tab::Shell
    } else if any(Tab::Subagents) {
        Tab::Subagents
    } else if any(Tab::Shell) {
        Tab::Shell
    } else {
        Tab::Queued
    };
    let inactive =
        app.tasks.tab == Tab::Shell && !tasks.iter().any(|task| task.status == "running");
    app.tasks.set_inactive(&app.state, inactive);
    app.slash = super::slash::Menu::default();
    app.mention = super::mention::Menu::default();
    app.selection.clear();
}

pub(super) fn handle(app: &mut App, key: KeyEvent, commands: &mpsc::Sender<Command>) -> bool {
    if !app.queue.expanded || app.queue.editing.is_some() {
        return false;
    }
    // Alt+Up / Alt+Down never move the list selection: they jump through the
    // transcript the menu is showing (the inspected task, or the main
    // conversation), exactly like they do with the menu closed.
    if key.modifiers == KeyModifiers::ALT && super::keyboard::jump(app, key.code) {
        return true;
    }
    let ctrl = key.modifiers == KeyModifiers::CONTROL;
    match key.code {
        KeyCode::Esc => app.close_menu(commands),
        KeyCode::Tab | KeyCode::Right | KeyCode::BackTab | KeyCode::Left => {
            let delta = if matches!(key.code, KeyCode::BackTab | KeyCode::Left)
                || key.modifiers.contains(KeyModifiers::SHIFT)
            {
                2
            } else {
                1
            };
            app.tasks.tab =
                [Tab::Queued, Tab::Subagents, Tab::Shell][(app.tasks.tab.index() + delta) % 3];
        }
        KeyCode::Char('a') if ctrl => {
            let inactive = !app.tasks.show_inactive;
            app.tasks.set_inactive(&app.state, inactive);
        }
        KeyCode::Up | KeyCode::Down => {
            select(app, if key.code == KeyCode::Up { -1 } else { 1 });
        }
        KeyCode::PageUp if app.viewed_task.is_some() => {
            app.scroll_from_bottom = app
                .scroll_from_bottom
                .saturating_add(usize::from(super::SCROLL_LINES));
        }
        KeyCode::PageDown if app.viewed_task.is_some() => {
            app.scroll_from_bottom = app
                .scroll_from_bottom
                .saturating_sub(usize::from(super::SCROLL_LINES));
        }
        KeyCode::PageUp | KeyCode::PageDown => {
            select(app, if key.code == KeyCode::PageUp { -8 } else { 8 })
        }
        KeyCode::Enter if key.modifiers == KeyModifiers::ALT && app.tasks.tab == Tab::Queued => {
            app.steer_selected(commands)
        }
        KeyCode::Enter if key.modifiers.is_empty() => {
            if app.tasks.tab == Tab::Queued {
                app.edit_queued();
            } else if app.tasks.tab == Tab::Subagents
                && let Some(task) = entries(&app.state, app.tasks.tab, app.tasks.show_inactive)
                    .get(app.tasks.selected[app.tasks.tab.index()])
            {
                let id = task.id.clone();
                app.open_task(id, commands);
            }
        }
        // Ctrl+D belongs exclusively to the terminal's double-press exit gesture.
        KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => return false,
        KeyCode::Delete => {
            if app.tasks.tab != Tab::Queued
                && let Some(task) = entries(&app.state, app.tasks.tab, app.tasks.show_inactive)
                    .get(app.tasks.selected[app.tasks.tab.index()])
                && task.status != "closed"
            {
                app.send(commands, Command::CancelTask(task.id.clone()));
            }
        }
        _ => {}
    }
    true
}
fn select(app: &mut App, delta: isize) {
    if app.tasks.tab == Tab::Queued {
        app.queue.select(delta);
    } else {
        let count = entries(&app.state, app.tasks.tab, app.tasks.show_inactive).len();
        let index = app.tasks.tab.index();
        app.tasks.selected[index] = app.tasks.selected[index]
            .saturating_add_signed(delta)
            .min(count.saturating_sub(1));
    }
}

/// Entry rows the selected tab shows, including the placeholder of an empty list.
fn visible_rows(app: &App) -> usize {
    let count = if app.tasks.tab == Tab::Queued {
        app.queue.messages.len()
    } else {
        entries(&app.state, app.tasks.tab, app.tasks.show_inactive).len()
    };
    count.clamp(1, MAX_ROWS)
}

/// Height the expanded menu wants: one row per entry plus its chrome. `None`
/// while it is closed or another screen owns the terminal.
pub(super) fn requested_height(app: &App) -> Option<u16> {
    (app.queue.expanded && matches!(app.screen, Screen::Conversation))
        .then(|| (visible_rows(app) + CHROME_ROWS) as u16)
}

/// Transcript rows the expanded menu takes above the input panel, so exactly
/// one blank row is left between the working band and its container. `available`
/// bounds the reservation to the rows the transcript can spare.
pub(super) fn reserved_rows(app: &App, panel_height: u16, available: u16) -> u16 {
    if app.queue.editing.is_some() {
        // While editing, the list moves above the input panel instead of covering it.
        return 0;
    }
    requested_height(app)
        .map(|height| height.saturating_sub(panel_height).min(available))
        .unwrap_or(0)
}

pub(super) fn popup(app: &App) -> Rect {
    let Some(wanted) = requested_height(app) else {
        return Rect::default();
    };
    let region = if app.queue.editing.is_some() {
        app.menu_region
    } else {
        app.tasks.region
    };
    let height = wanted.min(region.height);
    Rect::new(
        region.x,
        region.bottom().saturating_sub(height),
        region.width,
        height,
    )
}

/// Each status and selection state maps onto its own theme role. [`Theme::overlay`]
/// keeps inherited channels transparent, so the row's own selection band survives
/// while explicit foreground and background overrides still apply.
fn task_status(status: &str, selected: bool) -> (&str, Style) {
    let (label, role) = match (status, selected) {
        ("running", false) => ("Running", Role::TaskRunning),
        ("running", true) => ("Running", Role::TaskRunningSelected),
        ("completed", false) => ("Completed", Role::TaskCompleted),
        ("completed", true) => ("Completed", Role::TaskCompletedSelected),
        ("failed", false) => ("Failed", Role::TaskFailed),
        ("failed", true) => ("Failed", Role::TaskFailedSelected),
        ("cancelled", false) => ("Cancelled", Role::TaskCancelled),
        ("cancelled", true) => ("Cancelled", Role::TaskCancelledSelected),
        ("closed", false) => ("Closed", Role::TaskCancelled),
        ("closed", true) => ("Closed", Role::TaskCancelledSelected),
        (other, _) => return (other, Style::default()),
    };
    (label, Theme::overlay(role))
}

/// Normal text color without a background: the selected tab keeps the
/// container's own surface instead of gaining a highlight band.
fn selected_label() -> Style {
    Style::default().fg(Theme::text().fg.unwrap_or(Color::Reset))
}

/// Rows of the tab row, the two blank rows around the list and the hint row,
/// from the outside in. A container too short for all of them drops the blank
/// rows first and keeps the tab and hint rows as long as it can.
fn section_rows(height: u16) -> (u16, u16, u16, u16) {
    let tabs = height.min(1);
    let hints = height.saturating_sub(tabs).min(1);
    let gap_above = height.saturating_sub(tabs + hints).min(1);
    let gap_below = height.saturating_sub(tabs + hints + gap_above).min(1);
    (tabs, gap_above, gap_below, hints)
}

pub(super) fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    app.tasks.tabs.clear();
    app.tasks.close = Rect::default();
    app.tasks.list = Rect::default();
    if area.is_empty() {
        return;
    }
    frame.render_widget(Clear, area);
    frame.render_widget(Block::default().style(Theme::panel()), area);
    // The container brackets itself with half-block rows: it closes on the input
    // panel's own edge row and opens in the blank row the layout keeps free right
    // above it, so the menu blends into the surface instead of ending on a hard
    // edge. That row is the band's gap row or a transcript row reserved beside the
    // container, never a message row or a line of the draft.
    let blend = u16::from(area.height > 1);
    let content = Rect::new(area.x, area.y, area.width, area.height - blend);
    if blend > 0 {
        super::input::draw_edge(
            frame,
            Rect::new(area.x, content.bottom(), area.width, 1),
            "▀",
        );
    }
    if let Some(row) = app.tasks.opening {
        super::input::draw_edge(frame, Rect::new(area.x, row, area.width, 1), "▄");
    }
    let (tabs_rows, gap_above, gap_below, hints_rows) = section_rows(content.height);
    let tabs_area = Rect::new(content.x, content.y, content.width, tabs_rows);
    let list = Rect::new(
        content.x,
        content.y + tabs_rows + gap_above,
        content.width,
        content
            .height
            .saturating_sub(tabs_rows + gap_above + gap_below + hints_rows),
    );
    let hints_area = Rect::new(
        content.x,
        list.bottom() + gap_below,
        content.width,
        hints_rows,
    );
    // Insets need room for a tab label, the gap and the close label between them;
    // a narrower row drops the insets instead of the labels.
    let inset = if content.width >= HORIZONTAL_PADDING * 2 + CLOSE_LABEL.chars().count() as u16 + 2
    {
        HORIZONTAL_PADDING
    } else {
        0
    };
    // The close label keeps the tab labels' inset. On extremely narrow rows it
    // yields to the selected tab rather than drawing a partial, unclickable Esc.
    let label_room = inset + 2; // left inset, one label column, gap before the label
    let close = [CLOSE_LABEL, ""]
        .into_iter()
        .find(|label| {
            (label.chars().count() as u16) <= tabs_area.width.saturating_sub(inset + label_room)
        })
        .unwrap_or_default();
    let close_width = close.chars().count() as u16;
    let close_x = tabs_area.right().saturating_sub(inset + close_width);
    if close_width > 0 {
        app.tasks.close = Rect::new(close_x, tabs_area.y, close_width, tabs_area.height);
        frame.render_widget(Paragraph::new(close).style(Theme::muted()), app.tasks.close);
    }
    let labels_area = Rect::new(
        tabs_area.x,
        tabs_area.y,
        close_x
            .saturating_sub(tabs_area.x)
            .saturating_sub(u16::from(close_width > 0)),
        tabs_area.height,
    );
    // Columns the tab labels may use: they start at the left inset, and the one
    // column kept before the close label already separates the two.
    let usable = labels_area.width.saturating_sub(inset);
    let labels = if usable >= 33 {
        ["Queued messages", "Subagents", "Shell"]
    } else if usable >= 20 {
        ["Queue", "Agents", "Shell"]
    } else {
        ["Q", "A", "S"]
    };
    let mut x = labels_area.x + inset;
    for (tab, text) in [Tab::Queued, Tab::Subagents, Tab::Shell]
        .into_iter()
        .zip(labels)
        .filter(|(tab, _)| usable >= 7 || *tab == app.tasks.tab)
    {
        let width = (text.len() as u16).min(labels_area.right().saturating_sub(x));
        let rect = Rect::new(x, labels_area.y, width, labels_area.height);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                text,
                // Selection is a text color, never a background band: the tab
                // row keeps the container's own surface.
                if app.tasks.tab == tab {
                    selected_label()
                } else {
                    Theme::muted()
                },
            ))),
            rect,
        );
        app.tasks.tabs.push((tab, rect));
        x = x.saturating_add(width + 2).min(labels_area.right());
    }
    app.tasks.list = list;
    let menu = CandidateMenu { rows: list };
    if app.tasks.tab == Tab::Queued {
        app.queue.draw(frame, &menu);
    } else {
        let tasks = entries(&app.state, app.tasks.tab, app.tasks.show_inactive);
        let index = app.tasks.tab.index();
        let selected = app.tasks.selected[index].min(tasks.len().saturating_sub(1));
        app.tasks.selected[index] = selected;
        let rows = usize::from(list.height);
        let scroll = &mut app.tasks.scroll[index];
        *scroll = (*scroll).min(selected);
        if rows > 0 && selected >= *scroll + rows {
            *scroll = selected + 1 - rows;
        }
        *scroll = (*scroll).min(tasks.len().saturating_sub(rows));
        for (position, task) in tasks.iter().enumerate().skip(*scroll).take(rows) {
            if let Some(row) = menu.row(frame, position - *scroll, position == selected) {
                let label = markdown::sanitize(&task.description)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                let (status, color) = task_status(&task.status, position == selected);
                let status_style = row.primary.patch(color);
                let mut text = display::list_row(&label, status, row.content.width);
                let line = if status.width() >= usize::from(row.content.width) {
                    // A narrow row contains only the truncated status, not the title.
                    Line::styled(text, status_style)
                } else {
                    let status_text = text.split_off(text.len() - status.len());
                    Line::from(vec![
                        Span::styled(text, row.primary),
                        Span::styled(status_text, status_style),
                    ])
                };
                frame.render_widget(Paragraph::new(line), row.content);
            }
        }
    }
    let empty = if app.tasks.tab == Tab::Queued {
        app.queue.messages.is_empty()
    } else {
        entries(&app.state, app.tasks.tab, app.tasks.show_inactive).is_empty()
    };
    if empty && !list.is_empty() {
        frame.render_widget(
            Paragraph::new("No entries").style(Theme::muted()),
            list.inner(Margin::new(HORIZONTAL_PADDING, 0)),
        );
    }
    if !hints_area.is_empty() {
        let hint = if app.tasks.tab == Tab::Queued {
            "Enter edit · Alt+Enter steer · Tab / Left / Right switch tabs"
        } else if app.tasks.tab == Tab::Subagents {
            "Enter open · Del stop · Ctrl+A inactive · Tab / Left / Right switch tabs"
        } else {
            "Del stop · Ctrl+A inactive · Tab / Left / Right switch tabs"
        };
        frame.render_widget(
            Paragraph::new(super::slash::fit_detail(
                hint,
                usize::from(hints_area.width.saturating_sub(inset * 2)),
                None,
            ))
            .style(Theme::muted()),
            Rect::new(
                hints_area.x + inset,
                hints_area.y,
                hints_area.width.saturating_sub(inset * 2),
                hints_area.height,
            ),
        );
    }
}

pub(super) fn mouse(
    app: &mut App,
    event: crossterm::event::MouseEvent,
    commands: &mpsc::Sender<Command>,
) {
    use crossterm::event::{MouseButton, MouseEventKind};
    match event.kind {
        MouseEventKind::Up(MouseButton::Left) => {
            if app.tasks.close.contains((event.column, event.row).into()) {
                app.close_menu(commands);
            } else if let Some((tab, _)) = app
                .tasks
                .tabs
                .iter()
                .find(|(_, area)| area.contains((event.column, event.row).into()))
            {
                app.tasks.tab = *tab;
            } else if app.tasks.list.contains((event.column, event.row).into()) {
                if app.tasks.tab == Tab::Queued {
                    app.queue.click(event.row);
                } else {
                    let index = app.tasks.tab.index();
                    app.tasks.selected[index] = (app.tasks.scroll[index]
                        + usize::from(event.row.saturating_sub(app.tasks.list.y)))
                    .min(
                        entries(&app.state, app.tasks.tab, app.tasks.show_inactive)
                            .len()
                            .saturating_sub(1),
                    );
                }
            }
        }
        MouseEventKind::ScrollUp => select(app, -1),
        MouseEventKind::ScrollDown => select(app, 1),
        _ => {}
    }
}

impl App {
    pub(super) fn conversation_state(&self) -> &AgentState {
        self.task_view.as_ref().unwrap_or(&self.state)
    }
    pub(super) fn is_shell_view(&self) -> bool {
        if self.queue.editing.is_some() {
            return false;
        }
        self.viewed_task.as_ref().is_some_and(|id| {
            self.state
                .background_tasks
                .iter()
                .any(|task| &task.id == id && Tab::Shell.matches_kind(&task.kind))
        })
    }
    pub(super) fn open_task(&mut self, id: String, commands: &mpsc::Sender<Command>) {
        if !self.send(commands, Command::ViewTask(Some(id.clone()))) {
            return;
        }
        // The menu stays up while a viewer is shown: it keeps owning the keys, so
        // no input reaches the child and the editor keeps the main conversation's
        // own draft.
        if self.viewed_task.is_none() {
            self.main_scroll = self.scroll_from_bottom;
        }
        self.viewed_task = Some(id.clone());
        self.esc = super::rewind::EscTap::default();
        let mut placeholder = self.state.clone();
        placeholder.session_id = id;
        placeholder.items.clear();
        placeholder.session_title = "Loading task…".into();
        self.task_view = Some(placeholder);
        self.view_diagnostics.clear();
        self.scroll_from_bottom = 0;
        self.cache.invalidate();
        self.selection.clear();
        self.input_history.reset();
    }
    /// Close the menu, and with it any open task view: the viewer never outlives
    /// the menu, and the menu is the only place that accepts its keys.
    pub(super) fn close_menu(&mut self, commands: &mpsc::Sender<Command>) {
        if self.viewed_task.is_some() {
            // Without the core's acknowledgement the viewer would keep receiving
            // updates with no menu left to leave it from.
            if !self.send(commands, Command::ViewTask(None)) {
                return;
            }
            self.return_to_main();
        }
        self.close_queue();
    }
    pub(super) fn return_to_main(&mut self) {
        self.esc = super::rewind::EscTap::default();
        self.viewed_task = None;
        self.task_view = None;
        self.view_diagnostics.clear();
        self.scroll_from_bottom = self.main_scroll;
        self.cache.invalidate();
        self.selection.clear();
        self.input_history.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::{Update, keyboard, render, render_test};
    use ratatui::{Terminal, backend::TestBackend};
    fn row(buffer: &ratatui::buffer::Buffer, y: u16) -> String {
        (0..buffer.area.width)
            .map(|x| buffer[(x, y)].symbol())
            .collect()
    }
    fn item(kind: &str, text: &str) -> crate::protocol::ConversationItem {
        serde_json::from_value(serde_json::json!({"kind":kind,"text":text})).unwrap()
    }
    fn task(id: &str, kind: &str, status: &str) -> BackgroundTask {
        BackgroundTask {
            id: id.into(),
            kind: kind.into(),
            status: status.into(),
            description: format!("General: {id}"),
            output: "result".into(),
            progress: None,
        }
    }
    #[test]
    fn activity_menu_rejects_pastes_and_delayed_clipboard_results() {
        for kind in ["agent", "bash", "pwsh"] {
            let mut app = render_test::app();
            app.state.background_tasks = vec![task("viewed", kind, "completed")];
            app.editor.insert_str("main draft");
            let (tx, mut rx) = mpsc::channel(8);
            // A clipboard request started before the modal menu opened may finish later.
            app.request_clipboard_paste();
            assert!(app.clipboard_paste_pending);
            open_background(&mut app);
            app.open_task("viewed".into(), &tx);
            rx.try_recv().unwrap();
            app.handle(crossterm::event::Event::Paste("hidden paste".into()), &tx);
            assert_eq!(app.editor.expanded_text(), "main draft", "{kind}");
            app.finish_clipboard_paste(Ok(super::super::paste::Paste::Text("late paste".into())));
            assert_eq!(app.editor.expanded_text(), "main draft", "{kind}");
            assert!(!app.clipboard_paste_pending);
            app.request_clipboard_paste();
            assert!(!app.clipboard_paste_pending);
            app.close_menu(&tx);
            assert_eq!(app.editor.expanded_text(), "main draft");
            assert!(matches!(rx.try_recv().unwrap(), Command::ViewTask(None)));
        }

        // The menu owns input even before a viewer has been selected.
        let mut app = render_test::app();
        let (tx, _rx) = mpsc::channel(8);
        app.toggle_queue(&tx);
        app.handle(crossterm::event::Event::Paste("hidden paste".into()), &tx);
        app.finish_clipboard_paste(Ok(super::super::paste::Paste::Text("late paste".into())));
        assert!(app.editor.expanded_text().is_empty());
    }

    #[test]
    fn queue_editing_and_main_composer_still_accept_pastes() {
        let mut app = render_test::app();
        let (tx, _rx) = mpsc::channel(8);
        app.editor.insert_str("queued");
        app.enqueue_input();
        app.editor.insert_str("main draft");
        app.toggle_queue(&tx);
        app.edit_queued();
        app.handle(crossterm::event::Event::Paste(" terminal".into()), &tx);
        app.request_clipboard_paste();
        assert!(app.clipboard_paste_pending);
        app.finish_clipboard_paste(Ok(super::super::paste::Paste::Text(" clipboard".into())));
        assert_eq!(app.editor.expanded_text(), "queued terminal clipboard");
        app.save_queued();
        app.close_menu(&tx);
        assert_eq!(
            app.queue.messages[0].expanded_text(),
            "queued terminal clipboard"
        );
        assert_eq!(app.editor.expanded_text(), "main draft");
        app.handle(crossterm::event::Event::Paste(" terminal".into()), &tx);
        app.request_clipboard_paste();
        assert!(app.clipboard_paste_pending);
        app.finish_clipboard_paste(Ok(super::super::paste::Paste::Text(" clipboard".into())));
        assert_eq!(app.editor.expanded_text(), "main draft terminal clipboard");
    }

    #[test]
    fn viewer_page_keys_scroll_transcript_without_changing_task_selection() {
        for kind in ["agent", "bash", "pwsh"] {
            let mut app = render_test::app();
            app.state.background_tasks = vec![
                task("first", kind, "running"),
                task("second", kind, "running"),
            ];
            let (tx, mut rx) = mpsc::channel(8);
            open_background(&mut app);
            app.open_task("first".into(), &tx);
            rx.try_recv().unwrap();
            let index = app.tasks.tab.index();
            for code in [KeyCode::PageUp, KeyCode::PageUp] {
                keyboard::handle(&mut app, KeyEvent::new(code, KeyModifiers::NONE), &tx);
            }
            assert_eq!(
                app.scroll_from_bottom,
                usize::from(super::super::SCROLL_LINES) * 2
            );
            assert_eq!(app.tasks.selected[index], 0);
            keyboard::handle(
                &mut app,
                KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
                &tx,
            );
            assert_eq!(
                app.scroll_from_bottom,
                usize::from(super::super::SCROLL_LINES)
            );
            assert_eq!(app.tasks.selected[index], 0);
            for _ in 0..2 {
                keyboard::handle(
                    &mut app,
                    KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
                    &tx,
                );
            }
            assert_eq!(app.scroll_from_bottom, 0);
            assert!(app.queue.expanded);
            assert!(rx.try_recv().is_err());

            // Without a viewer, the same keys retain their list-paging behavior.
            app.close_menu(&tx);
            rx.try_recv().unwrap();
            open_background(&mut app);
            keyboard::handle(
                &mut app,
                KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
                &tx,
            );
            assert_eq!(app.tasks.selected[index], 1);
            assert_eq!(app.scroll_from_bottom, 0);
        }
    }

    #[test]
    fn viewer_alt_up_and_down_jump_between_child_messages() {
        for kind in ["agent", "bash", "pwsh"] {
            let mut app = render_test::app();
            app.state.background_tasks = vec![task("viewed", kind, "running")];
            let (tx, mut rx) = mpsc::channel(8);
            open_background(&mut app);
            if kind != "agent" {
                app.tasks.tab = Tab::Shell;
            }
            app.open_task("viewed".into(), &tx);
            rx.try_recv().unwrap();
            let mut child = app.state.clone();
            child.session_id = "viewed".into();
            child.items = vec![
                item("user", "first user\nline\nline\nline"),
                item("assistant", "first reply\n\nline\n\nline\n\nline\n\nline"),
                item("user", "second user\nline\nline\nline"),
                item("assistant", "second reply\n\nline\n\nline\n\nline\n\nline"),
            ];
            app.update(Update::TaskView {
                id: "viewed".into(),
                state: Some(Box::new(child)),
            });
            let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
            terminal
                .draw(|frame| render::render(frame, &mut app))
                .unwrap();
            let index = app.tasks.tab.index();
            let selected = app.tasks.selected[index];
            // Alt+Up walks the child's own messages, starting from the bottom.
            let mut scrolls = vec![app.scroll_from_bottom];
            for _ in 0..6 {
                keyboard::handle(&mut app, KeyEvent::new(KeyCode::Up, KeyModifiers::ALT), &tx);
                terminal
                    .draw(|frame| render::render(frame, &mut app))
                    .unwrap();
                scrolls.push(app.scroll_from_bottom);
            }
            assert!(scrolls[1] > 0, "{kind}: {scrolls:?}");
            for pair in scrolls.windows(2) {
                assert!(pair[1] >= pair[0], "{kind}: {scrolls:?}");
            }
            // One landing point per user message and per turn-final agent
            // message: the two user messages and the last reply.
            let landed: std::collections::BTreeSet<usize> = scrolls
                .iter()
                .copied()
                .filter(|scroll| *scroll > 0)
                .collect();
            assert_eq!(landed.len(), 3, "{kind}: {scrolls:?}");
            // Alt+Down returns to the bottom from anywhere.
            keyboard::handle(
                &mut app,
                KeyEvent::new(KeyCode::Down, KeyModifiers::ALT),
                &tx,
            );
            assert_eq!(app.scroll_from_bottom, 0, "{kind}");
            // The jumps move the transcript only: the menu keeps its own state
            // and no command reaches the child or the main session.
            assert_eq!(app.tasks.selected[index], selected, "{kind}");
            assert!(app.queue.expanded);
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn viewer_alt_jump_keys_stay_with_the_main_conversation_without_a_viewer() {
        let mut app = render_test::app();
        app.state.items = vec![
            item("user", "first user\nline\nline\nline"),
            item("assistant", "first reply\n\nline\n\nline\n\nline\n\nline"),
        ];
        app.state.background_tasks = vec![task("agent", "agent", "running")];
        let (tx, mut rx) = mpsc::channel(8);
        open_background(&mut app);
        let index = app.tasks.tab.index();
        let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        keyboard::handle(&mut app, KeyEvent::new(KeyCode::Up, KeyModifiers::ALT), &tx);
        assert!(app.scroll_from_bottom > 0);
        assert_eq!(app.tasks.selected[index], 0);
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Down, KeyModifiers::ALT),
            &tx,
        );
        assert_eq!(app.scroll_from_bottom, 0);
        assert_eq!(app.tasks.selected[index], 0);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn switching_or_reopening_tasks_preserves_the_original_main_scroll() {
        let mut app = render_test::app();
        app.state.background_tasks = vec![
            task("agent", "agent", "completed"),
            task("shell", "bash", "completed"),
        ];
        app.scroll_from_bottom = 30;
        let (tx, mut rx) = mpsc::channel(8);
        open_background(&mut app);
        for id in ["agent", "agent", "shell"] {
            app.open_task(id.into(), &tx);
            assert!(
                matches!(rx.try_recv().unwrap(), Command::ViewTask(Some(viewed)) if viewed == id)
            );
            assert_eq!(app.main_scroll, 30);
            assert_eq!(app.scroll_from_bottom, 0);
            app.scroll_from_bottom = 7;
        }
        app.close_menu(&tx);
        assert_eq!(app.scroll_from_bottom, 30);
        assert!(matches!(rx.try_recv().unwrap(), Command::ViewTask(None)));

        // A later visit starts a fresh main-position snapshot.
        app.scroll_from_bottom = 12;
        open_background(&mut app);
        app.open_task("agent".into(), &tx);
        assert_eq!(app.main_scroll, 12);
        app.close_menu(&tx);
        assert_eq!(app.scroll_from_bottom, 12);
    }

    #[test]
    fn task_status_colors_preserve_titles_alignment_and_selection_backgrounds() {
        // Unprobed selections reverse terminal defaults; status colors must
        // not carry an ANSI foreground into that reversed band.
        let statuses = [
            ("running", "Running", Color::Indexed(6), Color::Reset),
            ("completed", "Completed", Color::Indexed(2), Color::Reset),
            ("failed", "Failed", Color::Indexed(1), Color::Reset),
            ("cancelled", "Cancelled", Color::Indexed(3), Color::Reset),
            ("unknown", "unknown", Color::Reset, Color::Reset),
        ];
        for kind in ["agent", "bash", "pwsh"] {
            let mut app = render_test::app();
            app.state.background_tasks = statuses
                .iter()
                .map(|(status, _, _, _)| task(status, kind, status))
                .collect();
            open_background(&mut app);
            app.tasks.set_inactive(&app.state, true);
            let index = app.tasks.tab.index();
            let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
            for selected in 0..statuses.len() {
                app.tasks.selected[index] = selected;
                terminal
                    .draw(|frame| render::render(frame, &mut app))
                    .unwrap();
                let buffer = terminal.backend().buffer();
                let list = app.tasks.list;
                assert_eq!(list.height, statuses.len() as u16);
                for (position, (status, label, normal, highlighted)) in statuses.iter().enumerate()
                {
                    let y = list.y + position as u16;
                    let row_style = if position == selected {
                        Theme::selected()
                    } else {
                        Theme::panel()
                    };
                    let expected_color = if *status == "unknown" {
                        row_style.fg.unwrap()
                    } else if position == selected {
                        *highlighted
                    } else {
                        *normal
                    };
                    let status_x = list.right() - HORIZONTAL_PADDING - label.len() as u16;
                    for (offset, ch) in label.chars().enumerate() {
                        let cell = &buffer[(status_x + offset as u16, y)];
                        assert_eq!(cell.symbol(), ch.to_string(), "{kind}: {status}");
                        assert_eq!(cell.fg, expected_color, "{kind}: {status}");
                    }
                    for x in list.x..list.right() {
                        assert_eq!(buffer[(x, y)].bg, row_style.bg.unwrap());
                    }
                    assert_eq!(
                        buffer[(list.x + HORIZONTAL_PADDING, y)].fg,
                        row_style.fg.unwrap()
                    );
                    assert!(row(buffer, y).starts_with("  General: "));
                    assert!(row(buffer, y).ends_with(&format!("{label}  ")));
                }
            }
        }
    }

    #[test]
    fn task_status_maps_statuses_onto_roles_without_overriding_row_backgrounds() {
        for (status, selected, role) in [
            ("running", false, Role::TaskRunning),
            ("running", true, Role::TaskRunningSelected),
            ("completed", false, Role::TaskCompleted),
            ("completed", true, Role::TaskCompletedSelected),
            ("failed", false, Role::TaskFailed),
            ("failed", true, Role::TaskFailedSelected),
            ("cancelled", false, Role::TaskCancelled),
            ("cancelled", true, Role::TaskCancelledSelected),
            ("closed", false, Role::TaskCancelled),
            ("closed", true, Role::TaskCancelledSelected),
        ] {
            let (label, style) = task_status(status, selected);
            assert!(!label.is_empty(), "{status}");
            assert_eq!(style, Theme::overlay(role), "{status}, selected={selected}");
        }
        // The selected roles inherit their background, which the overlay keeps
        // transparent so the row's selection band shows through untouched.
        for selected in [true, false] {
            for status in ["running", "completed", "failed", "cancelled", "closed"] {
                assert_eq!(task_status(status, selected).1.bg, None, "{status}");
            }
        }
        // An unknown status keeps its raw label and leaves the row untouched.
        assert_eq!(task_status("unknown", true), ("unknown", Style::default()));
    }

    #[test]
    fn narrow_task_rows_keep_truncated_status_text_colored() {
        for kind in ["agent", "bash", "pwsh"] {
            for (status, label, normal, highlighted) in [
                ("running", "Running", Color::Indexed(6), Color::Reset),
                ("completed", "Completed", Color::Indexed(2), Color::Reset),
                ("failed", "Failed", Color::Indexed(1), Color::Reset),
                ("cancelled", "Cancelled", Color::Indexed(3), Color::Reset),
            ] {
                for width in [1, 4, 5, 8, 10] {
                    let mut app = render_test::app();
                    app.state.background_tasks =
                        vec![task("first", kind, status), task("second", kind, status)];
                    open_background(&mut app);
                    app.tasks.set_inactive(&app.state, true);
                    let index = app.tasks.tab.index();
                    let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
                    for selected in [0, 1] {
                        app.tasks.selected[index] = selected;
                        terminal
                            .draw(|frame| render::render(frame, &mut app))
                            .unwrap();
                        let content = app.tasks.list.inner(Margin::new(HORIZONTAL_PADDING, 0));
                        let expected_color = if selected == 0 { highlighted } else { normal };
                        let expected_bg = if selected == 0 {
                            Theme::selected().bg.unwrap()
                        } else {
                            Theme::panel().bg.unwrap()
                        };
                        for (offset, ch) in
                            label.chars().take(usize::from(content.width)).enumerate()
                        {
                            let cell = &terminal.backend().buffer()
                                [(content.x + offset as u16, content.y)];
                            assert_eq!(cell.symbol(), ch.to_string());
                            assert_eq!(cell.fg, expected_color, "{kind}: {status}, width={width}");
                            assert_eq!(cell.bg, expected_bg);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn summary_matches_requested_wording_and_active_counts() {
        let mut app = render_test::app();
        app.state.background_tasks = vec![task("one", "agent", "running")];
        assert_eq!(summary(&app).as_deref(), Some("[+] 1 background task"));
        app.queue.messages.push_back(super::super::input::draft());
        app.state
            .background_tasks
            .push(task("two", "bash", "running"));
        app.state
            .background_tasks
            .push(task("done", "bash", "completed"));
        assert_eq!(
            summary(&app).as_deref(),
            Some("[+] 1 queued message | 2 background tasks")
        );
    }
    #[test]
    fn the_container_opens_with_a_half_block_row_without_a_working_band() {
        let mut app = render_test::app();
        app.state.busy = false;
        // A finished task leaves the menu with content while nothing is running and
        // no message is queued, so no band reserves a blank row above it.
        app.state.background_tasks = vec![task("shell", "bash", "completed")];
        open_background(&mut app);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let popup = popup(&app);
        let buffer = terminal.backend().buffer();
        for x in 0..80 {
            assert_eq!(
                buffer[(x, popup.y - 1)].symbol(),
                render_test::edge_symbol("▄")
            );
            assert_eq!(buffer[(x, popup.y - 1)].fg, Theme::panel().bg.unwrap());
            assert_eq!(buffer[(x, popup.y - 1)].bg, Theme::text().bg.unwrap());
        }
        // The row belongs to the container: the messages end at or above it.
        assert!(
            app.message_area.bottom() < popup.y,
            "{:?}",
            app.message_area
        );
    }

    #[test]
    fn a_container_inside_the_input_panel_keeps_the_draft_line_above_it() {
        let mut app = render_test::app();
        // A long draft makes the input panel taller than the container, which then
        // sits inside the panel. There the panel's own surface already continues
        // above it, so it blends nothing and leaves the draft readable.
        app.editor.insert_str(
            (1..=12)
                .map(|line| format!("draft line {line}"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        app.state.background_tasks = vec![task("shell", "bash", "completed")];
        open_background(&mut app);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let popup = popup(&app);
        assert!(app.tasks.opening.is_none());
        let row: String = (0..80)
            .map(|x| terminal.backend().buffer()[(x, popup.y - 1)].symbol())
            .collect();
        assert!(row.contains("draft line 9"), "{row}");
    }

    #[test]
    fn opening_the_picker_lands_on_a_tab_with_content_and_falls_back_to_the_queue() {
        let mut app = render_test::app();
        app.queue.messages.push_back(super::super::input::draft());
        open_background(&mut app);
        // Nothing to inspect: the queue tab is the one that can have content.
        assert!(app.tasks.tab == Tab::Queued);
        app.state.background_tasks = vec![task("shell", "bash", "completed")];
        open_background(&mut app);
        // A finished shell job still belongs to the shell tab.
        assert!(app.tasks.tab == Tab::Shell);
        app.state.background_tasks = vec![task("agent", "agent", "closed")];
        open_background(&mut app);
        // A closed subagent opens on subagents tab but inactive is not automatically shown.
        assert_eq!(app.tasks.tab, Tab::Subagents);
        assert!(!app.tasks.show_inactive);
    }

    #[test]
    fn steering_the_last_queued_message_ends_the_menu_and_its_viewer_together() {
        let mut app = render_test::app();
        app.state.background_tasks = vec![task("agent", "agent", "running")];
        app.queue.messages.push_back(super::super::input::draft());
        let (tx, mut rx) = mpsc::channel(8);
        app.open_task("agent".into(), &tx);
        rx.try_recv().unwrap();
        // The queue tab is one key away, and steering from it must not leave the
        // viewer behind without the menu that owns its keys.
        app.tasks.tab = Tab::Queued;
        app.steer_selected(&tx);
        assert!(matches!(
            rx.try_recv().unwrap(),
            Command::QueuedPrompt { steer: true, .. }
        ));
        assert!(!app.queue.expanded);
        assert!(app.viewed_task.is_none());
        assert!(matches!(rx.try_recv().unwrap(), Command::ViewTask(None)));
    }

    #[test]
    fn tabs_open_live_conversations_and_escape_returns_with_the_main_draft() {
        let mut app = render_test::app();
        app.state.background_tasks = vec![
            task("agent", "agent", "running"),
            task("shell", "bash", "running"),
        ];
        app.editor.insert_str("main draft");
        let (tx, mut rx) = mpsc::channel(8);
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL),
            &tx,
        );
        assert!(app.queue.expanded);
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Right, KeyModifiers::NONE),
            &tx,
        );
        assert!(app.tasks.tab == Tab::Shell);
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Left, KeyModifiers::NONE),
            &tx,
        );
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &tx,
        );
        assert!(matches!(rx.try_recv().unwrap(), Command::ViewTask(Some(id)) if id == "agent"));
        let mut child = app.state.clone();
        child.session_id = "agent".into();
        child.items.clear();
        app.update(Update::TaskView {
            id: "agent".into(),
            state: Some(Box::new(child)),
        });
        assert_eq!(app.conversation_state().session_id, "agent");
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &tx,
        );
        assert!(app.viewed_task.is_none());
        assert_eq!(app.editor.expanded_text(), "main draft");
        assert!(matches!(rx.try_recv().unwrap(), Command::ViewTask(None)));
    }
    #[test]
    fn ctrl_o_opens_the_background_picker_and_keeps_owning_the_viewer_keys() {
        let mut app = render_test::app();
        app.state.busy = false;
        app.state.background_tasks = vec![task("agent", "agent", "running")];
        let (tx, mut rx) = mpsc::channel(8);
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL),
            &tx,
        );
        assert!(app.queue.expanded);
        assert!(app.tasks.tab == Tab::Subagents);
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &tx,
        );
        assert!(matches!(rx.try_recv().unwrap(), Command::ViewTask(Some(id)) if id == "agent"));
        let mut child = app.state.clone();
        child.session_id = "agent".into();
        child.busy = false;
        app.update(Update::TaskView {
            id: "agent".into(),
            state: Some(Box::new(child)),
        });
        // The viewer never outlives the menu, and the menu keeps every key: no
        // child prompt can reach the child, the main input or the main queue.
        assert!(app.queue.expanded);
        for key in [KeyCode::Char('x'), KeyCode::Char('y'), KeyCode::Char('z')] {
            keyboard::handle(&mut app, KeyEvent::new(key, KeyModifiers::NONE), &tx);
        }
        assert!(app.editor.expanded_text().is_empty());
        assert!(app.queue.messages.is_empty());
        // Closing the menu returns to the main conversation.
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &tx,
        );
        assert!(!app.queue.expanded);
        assert!(app.viewed_task.is_none());
        assert!(matches!(rx.try_recv().unwrap(), Command::ViewTask(None)));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn tab_selection_survives_updates_stop_is_local_and_removed_view_restores_main() {
        let mut app = render_test::app();
        app.state.background_tasks = vec![
            task("a", "agent", "running"),
            task("b", "agent", "running"),
            task("shell", "bash", "completed"),
        ];
        app.editor.insert_str("main draft");
        let (tx, mut rx) = mpsc::channel(8);
        open_background(&mut app);
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            &tx,
        );
        let mut next = app.state.clone();
        next.background_tasks.swap(0, 1);
        app.update(Update::State(next));
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE),
            &tx,
        );
        assert!(matches!(rx.try_recv().unwrap(), Command::CancelTask(id) if id == "b"));
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &tx,
        );
        rx.try_recv().unwrap();
        let mut child = app.state.clone();
        child.session_id = "b".into();
        app.update(Update::TaskView {
            id: "stale".into(),
            state: Some(Box::new(child)),
        });
        assert_eq!(app.conversation_state().session_title, "Loading task…");
        let mut next = app.state.clone();
        next.background_tasks.retain(|task| task.id != "b");
        app.update(Update::State(next));
        assert!(app.viewed_task.is_none());
        assert_eq!(app.editor.expanded_text(), "main draft");
        open_background(&mut app);
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Right, KeyModifiers::NONE),
            &tx,
        );
        assert!(entries(&app.state, app.tasks.tab, app.tasks.show_inactive).is_empty());
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
            &tx,
        );
        assert_eq!(
            entries(&app.state, app.tasks.tab, app.tasks.show_inactive).len(),
            1
        );
    }

    #[test]
    fn toggling_inactive_entries_preserves_selected_task_identity() {
        let mut app = render_test::app();
        app.state.background_tasks = vec![
            task("finished", "agent", "completed"),
            task("first", "agent", "running"),
            task("selected", "agent", "running"),
        ];
        let (tx, mut rx) = mpsc::channel(8);
        open_background(&mut app);
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            &tx,
        );
        assert_eq!(app.tasks.selected[Tab::Subagents.index()], 1);
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
            &tx,
        );
        assert_eq!(app.tasks.selected[Tab::Subagents.index()], 2);
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
            &tx,
        );
        assert_eq!(app.tasks.selected[Tab::Subagents.index()], 1);
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &tx,
        );
        assert!(matches!(rx.try_recv().unwrap(), Command::ViewTask(Some(id)) if id == "selected"));
    }

    #[test]
    fn expanded_menu_fills_the_band_gap_and_blends_below_like_the_input_panel() {
        let mut app = render_test::app();
        app.state.busy = true;
        app.state.background_tasks = vec![task("agent", "agent", "running")];
        open_background(&mut app);
        assert!(app.tasks.tab == Tab::Subagents);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let band = app.queue.heading_area;
        let area = popup(&app);
        assert!(row(buffer, band.y).ends_with("[-] 1 background task  "));
        // Exactly one row between the working band and the container, and it is
        // the half-block row that opens the container, not a blank row.
        assert_eq!(area.y, band.y + 2);
        for x in 0..80 {
            assert_eq!(
                buffer[(x, band.y + 1)].symbol(),
                render_test::edge_symbol("▄")
            );
            assert_eq!(buffer[(x, band.y + 1)].fg, Theme::panel().bg.unwrap());
            assert_eq!(buffer[(x, band.y + 1)].bg, Theme::text().bg.unwrap());
        }
        // The tab row is the top of the container: tabs on the left, the close
        // label on the right instead of the summary the band above already shows,
        // inset two blank columns from the edge.
        assert!(row(buffer, area.y).starts_with("  Queued messages"));
        let tabs_row = row(buffer, area.y);
        assert!(tabs_row.ends_with("Esc  "), "{tabs_row}");
        assert!(!tabs_row.contains("[x]"), "{tabs_row}");
        assert_eq!(tabs_row.len(), 80);
        for x in 78..80 {
            assert_eq!(buffer[(x, area.y)].bg, Theme::panel().bg.unwrap());
        }
        assert!(!tabs_row.contains("background task"));
        // Selection is a text color, never a highlight band.
        assert_eq!(buffer[(2, area.y)].fg, Theme::muted().fg.unwrap());
        let selected = app.tasks.tabs[1].1.x;
        assert_eq!(buffer[(selected, area.y)].fg, Theme::text().fg.unwrap());
        assert_eq!(buffer[(selected, area.y)].bg, Theme::panel().bg.unwrap());
        // One blank row on each side of the list, and the hints carry no Esc close.
        let list = app.tasks.list;
        assert_eq!(list.y, area.y + 2);
        assert!(row(buffer, list.bottom()).trim().is_empty());
        let hint = row(buffer, list.bottom() + 1);
        assert!(hint.contains("Enter open"), "{hint}");
        assert!(!hint.contains("Esc"), "{hint}");
        // The container closes on the input panel's own half-block blend row.
        assert_eq!(area.bottom(), 23);
        for x in 0..80 {
            assert_eq!(
                buffer[(x, area.bottom() - 1)].symbol(),
                render_test::edge_symbol("▀")
            );
            assert_eq!(
                buffer[(x, area.bottom() - 1)].fg,
                Theme::panel().bg.unwrap()
            );
            assert_eq!(buffer[(x, area.bottom() - 1)].bg, Theme::text().bg.unwrap());
        }
    }

    #[test]
    fn main_acks_and_errors_leave_the_viewed_child_transcript_alone() {
        let mut app = render_test::app();
        app.state.background_tasks = vec![task("agent", "agent", "running")];
        app.editor.insert_str("submitted parent prompt");
        app.pending_prompt = true;
        let (tx, _rx) = mpsc::channel(8);
        app.open_task("agent".into(), &tx);
        app.update(Update::Applied(
            crate::ui::Action::Prompt,
            app.state.clone(),
        ));
        assert!(app.editor.expanded_text().is_empty());
        app.scroll_from_bottom = 4;
        let mut state = app.state.clone();
        state.error = Some("MAIN_ERROR".into());
        app.update(Update::State(state));
        // Main errors stay in the main transcript and leave the viewer alone.
        assert!(app.view_diagnostics.is_empty());
        assert_eq!(app.diagnostics.last().unwrap().item.text, "MAIN_ERROR");
        assert_eq!(app.scroll_from_bottom, 4);
    }

    #[test]
    fn ctrl_d_only_confirms_exit_in_every_tasks_tab() {
        for tab in [Tab::Queued, Tab::Subagents, Tab::Shell] {
            for status in ["running", "completed", "closed", "empty"] {
                let mut app = render_test::app();
                if status != "empty" {
                    app.state.background_tasks = vec![
                        task("agent", "agent", status),
                        task("shell", "bash", status),
                    ];
                }
                app.editor.insert_str("main draft");
                let (tx, mut rx) = mpsc::channel(8);
                open_background(&mut app);
                app.tasks.tab = tab;
                app.tasks.set_inactive(&app.state, true);
                let key = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
                assert!(!keyboard::handle(&mut app, key, &tx));
                assert!(app.exit_until.is_some());
                assert!(rx.try_recv().is_err());
                assert_eq!(app.editor.expanded_text(), "main draft");
                assert!(app.queue.expanded);
                let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
                terminal
                    .draw(|frame| render::render(frame, &mut app))
                    .unwrap();
                assert!(
                    row(terminal.backend().buffer(), 23).contains("Press Ctrl+D again to exit")
                );
                assert!(keyboard::handle(&mut app, key, &tx));
                assert!(rx.try_recv().is_err());
            }
        }
    }

    #[test]
    fn shell_menu_lists_commands_without_opening_a_view_and_can_stop_the_selection() {
        for kind in ["bash", "pwsh"] {
            for status in ["running", "completed"] {
                let mut app = render_test::app();
                let mut shell = task("shell", kind, status);
                shell.description = "npm run dev -- --host".into();
                app.state.background_tasks = vec![shell];
                app.editor.insert_str("main draft");
                let main_id = app.state.session_id.clone();
                let (tx, mut rx) = mpsc::channel(8);
                keyboard::handle(
                    &mut app,
                    KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL),
                    &tx,
                );
                assert!(app.tasks.tab == Tab::Shell);
                app.scroll_from_bottom = 7;
                let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
                terminal
                    .draw(|frame| render::render(frame, &mut app))
                    .unwrap();
                let buffer = terminal.backend().buffer();
                assert!(row(buffer, app.tasks.list.y).contains("npm run dev -- --host"));
                let hint = row(buffer, app.tasks.list.bottom() + 1);
                assert!(hint.contains("Del stop"), "{hint}");
                assert!(!hint.contains("Ctrl+D"), "{hint}");
                assert!(!hint.contains("Enter"), "{hint}");
                let scroll = app.scroll_from_bottom;
                keyboard::handle(
                    &mut app,
                    KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                    &tx,
                );
                assert!(rx.try_recv().is_err());
                assert!(app.viewed_task.is_none());
                assert!(app.task_view.is_none());
                assert_eq!(app.conversation_state().session_id, main_id);
                assert_eq!(app.scroll_from_bottom, scroll);
                assert_eq!(app.editor.expanded_text(), "main draft");
                assert!(app.queue.expanded);
                assert!(!keyboard::handle(
                    &mut app,
                    KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE),
                    &tx,
                ));
                assert!(matches!(rx.try_recv().unwrap(), Command::CancelTask(id) if id == "shell"));
                assert!(rx.try_recv().is_err());
                assert!(app.exit_until.is_none());
            }
        }
    }

    #[test]
    fn clicking_esc_closes_every_tab_and_returns_from_subagent_views() {
        use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
        for tab in [Tab::Queued, Tab::Subagents, Tab::Shell] {
            for width in [5, 20, 80] {
                for offset in 0..3 {
                    let mut app = render_test::app();
                    app.state.background_tasks = vec![
                        task("agent", "agent", "running"),
                        task("shell", "bash", "running"),
                    ];
                    app.editor.insert_str("main draft");
                    app.scroll_from_bottom = 9;
                    let (tx, mut rx) = mpsc::channel(8);
                    open_background(&mut app);
                    app.tasks.tab = tab;
                    if tab == Tab::Subagents {
                        app.open_task("agent".into(), &tx);
                        assert!(matches!(rx.try_recv().unwrap(), Command::ViewTask(Some(_))));
                    }
                    let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
                    terminal
                        .draw(|frame| render::render(frame, &mut app))
                        .unwrap();
                    let close = app.tasks.close;
                    assert_eq!(close.width, 3);
                    let event = |kind| {
                        Event::Mouse(MouseEvent {
                            kind,
                            column: close.x + offset,
                            row: close.y,
                            modifiers: KeyModifiers::NONE,
                        })
                    };
                    app.handle(event(MouseEventKind::Down(MouseButton::Left)), &tx);
                    assert!(app.queue.expanded);
                    app.handle(event(MouseEventKind::Up(MouseButton::Left)), &tx);
                    assert!(!app.queue.expanded);
                    assert!(app.viewed_task.is_none());
                    assert!(app.task_view.is_none());
                    assert_eq!(app.editor.expanded_text(), "main draft");
                    if tab == Tab::Subagents {
                        assert!(matches!(rx.try_recv().unwrap(), Command::ViewTask(None)));
                    }
                    assert!(rx.try_recv().is_err());
                }
            }
        }
    }

    #[test]
    fn esc_hit_target_disappears_when_the_row_cannot_fit_the_label() {
        let mut app = render_test::app();
        app.state.background_tasks = vec![task("shell", "bash", "running")];
        open_background(&mut app);
        for width in [80, 1] {
            let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
            terminal
                .draw(|frame| render::render(frame, &mut app))
                .unwrap();
            assert_eq!(app.tasks.close.is_empty(), width == 1);
        }
    }

    #[test]
    fn global_session_operations_use_main_busy_state_not_observed_child_busy_state() {
        let mut app = render_test::app();
        app.state.busy = false;
        app.state.background_tasks = vec![task("agent", "agent", "running")];
        let (tx, mut rx) = mpsc::channel(8);
        app.open_task("agent".into(), &tx);
        rx.try_recv().unwrap();
        let mut child = app.state.clone();
        child.session_id = "agent".into();
        child.busy = true;
        app.update(Update::TaskView {
            id: "agent".into(),
            state: Some(Box::new(child)),
        });
        app.request_session(&tx, Command::NewSession);
        assert!(matches!(rx.try_recv().unwrap(), Command::NewSession));
        let mut new = app.state.clone();
        new.session_id = "new-main".into();
        new.background_tasks.clear();
        app.update(Update::Applied(crate::ui::Action::Session, new));
        assert!(app.viewed_task.is_none());
        assert_eq!(app.conversation_state().session_id, "new-main");
        assert!(app.editor.expanded_text().is_empty());
    }

    #[test]
    fn reload_acknowledgement_clears_the_submitted_command_when_tasks_are_removed() {
        let mut app = render_test::app();
        app.state.background_tasks = vec![task("agent", "agent", "running")];
        app.editor.insert_str("/reload");
        app.pending_reload = true;
        let (tx, _rx) = mpsc::channel(8);
        app.open_task("agent".into(), &tx);
        let mut state = app.state.clone();
        state.background_tasks.clear();
        app.update(Update::Applied(crate::ui::Action::Reload, state));
        assert!(app.viewed_task.is_none());
        assert!(app.editor.expanded_text().is_empty());
        assert!(!app.input_pending());
    }

    #[test]
    fn the_loading_placeholder_is_replaced_by_the_first_live_snapshot() {
        let mut app = render_test::app();
        app.state.busy = false;
        app.state.background_tasks = vec![task("agent", "agent", "completed")];
        let (tx, mut rx) = mpsc::channel(8);
        app.open_task("agent".into(), &tx);
        rx.try_recv().unwrap();
        assert_eq!(app.conversation_state().session_title, "Loading task…");
        let mut child = app.state.clone();
        child.session_id = "agent".into();
        child.session_title = "Reviewer".into();
        app.update(Update::TaskView {
            id: "agent".into(),
            state: Some(Box::new(child)),
        });
        assert_eq!(app.conversation_state().session_title, "Reviewer");
    }

    #[test]
    fn entering_task_view_disarms_deferred_main_abort() {
        let mut app = render_test::app();
        app.state.busy = true;
        app.state.background_tasks = vec![task("agent", "agent", "running")];
        let (tx, mut rx) = mpsc::channel(8);
        let now = std::time::Instant::now();
        app.escape(now);
        app.open_task("agent".into(), &tx);
        assert!(matches!(rx.try_recv().unwrap(), Command::ViewTask(Some(_))));
        app.tick(now + super::super::rewind::TAP_WINDOW, &tx);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn collapsed_summary_is_right_aligned_above_input_and_narrow_tabs_remain_visible() {
        let mut app = render_test::app();
        app.state.background_tasks = vec![
            task("agent", "agent", "running"),
            task("shell", "bash", "running"),
        ];
        app.queue.messages.push_back(super::super::input::draft());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let heading = app.queue.heading_area;
        assert_eq!(heading.right(), 78);
        let row = (0..80)
            .map(|x| terminal.backend().buffer()[(x, heading.y)].symbol())
            .collect::<String>();
        assert!(row.ends_with("[+] 1 queued message | 2 background tasks  "));
        // The summary heading binds the TaskSummary role.
        assert_eq!(
            terminal.backend().buffer()[(heading.x, heading.y)].fg,
            Theme::style(Role::TaskSummary).fg.unwrap()
        );
        open_background(&mut app);
        app.tasks.tab = Tab::Shell;
        for width in [5, 8, 12, 20, 30, 80] {
            let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
            terminal
                .draw(|frame| render::render(frame, &mut app))
                .unwrap();
            assert!(
                app.tasks
                    .tabs
                    .iter()
                    .any(|(tab, area)| *tab == Tab::Shell && area.width > 0)
            );
            let row: String = (0..width)
                .map(|x| terminal.backend().buffer()[(x, app.tasks.tabs[0].1.y)].symbol())
                .collect();
            // Esc is reachable without a separate [x] affordance, even at width 5.
            assert!(row.contains("Esc"), "{width}: {row}");
            assert!(!row.contains("[x]"), "{width}: {row}");
            if width >= 20 {
                assert_eq!(
                    app.tasks
                        .tabs
                        .iter()
                        .filter(|(_, area)| area.width > 0)
                        .count(),
                    3
                );
            }
        }
    }

    #[test]
    fn viewer_caption_names_the_task_alone_without_covering_context_usage() {
        let mut app = render_test::app();
        app.state.background_tasks = vec![task("agent", "agent", "running")];
        let (tx, _rx) = mpsc::channel(8);
        app.open_task("agent".into(), &tx);
        let mut child = app.state.clone();
        child.session_id = "agent".into();
        child.items.clear();
        child.session_title = "Security reviewer".into();
        child.model_name = "gpt-5-codex".into();
        child.thinking_level = "high".into();
        app.update(Update::TaskView {
            id: "agent".into(),
            state: Some(Box::new(child)),
        });
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let screen = render_test::screen(&terminal);
        // The status row names the task where the model and thinking level sit in
        // the main conversation, and the context usage keeps its own columns.
        assert!(screen.contains("Security reviewer"), "{screen}");
        assert!(!screen.contains("gpt-5-codex"), "{screen}");
        assert!(!screen.contains("Esc: main"), "{screen}");
    }

    #[test]
    fn popup_covers_input_not_entire_screen_and_tiny_terminals_are_safe() {
        for width in [1, 5, 20, 80] {
            for height in 1..=24 {
                let mut app = render_test::app();
                app.state.background_tasks = vec![task("agent", "agent", "running")];
                open_background(&mut app);
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal
                    .draw(|frame| render::render(frame, &mut app))
                    .unwrap();
                if width == 80 && height == 24 {
                    let area = popup(&app);
                    assert_eq!(area.bottom(), 23);
                    assert!(area.height < 12);
                    let text = terminal
                        .backend()
                        .buffer()
                        .content
                        .iter()
                        .map(|cell| cell.symbol())
                        .collect::<String>();
                    assert!(text.contains("Queued messages"));
                    assert!(text.contains("General: agent"));
                    assert!(matches!(app.screen, Screen::Conversation));
                }
            }
        }
    }

    #[test]
    fn closed_subagents_are_inactive_and_hidden_by_default() {
        let mut app = render_test::app();
        app.state.background_tasks = vec![
            task("run-agent", "agent", "running"),
            task("closed-agent", "agent", "closed"),
            task("done-agent", "agent", "completed"),
            task("failed-agent", "agent", "failed"),
            task("cancelled-agent", "agent", "cancelled"),
            task("run-bash", "bash", "running"),
            task("run-pwsh", "pwsh", "running"),
            task("closed-bash", "bash", "closed"),
            task("closed-pwsh", "pwsh", "closed"),
        ];

        // Default active-only filter: show_inactive is false.
        // Closed subagent is inactive and hidden alongside completed/failed/cancelled.
        let active_agents = entries(&app.state, Tab::Subagents, false);
        let ids: Vec<&str> = active_agents.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, vec!["run-agent"]);

        // Shell tab preserves existing active-only behavior (only "running" is visible for shell tasks).
        let active_shell = entries(&app.state, Tab::Shell, false);
        let shell_ids: Vec<&str> = active_shell.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(shell_ids, vec!["run-bash", "run-pwsh"]);

        // When inactive is toggled on, all subagents are visible.
        let all_agents = entries(&app.state, Tab::Subagents, true);
        assert_eq!(all_agents.len(), 5);
    }

    #[test]
    fn closed_subagent_renders_with_capitalized_label_and_cancelled_role() {
        let (label_unselected, style_unselected) = task_status("closed", false);
        assert_eq!(label_unselected, "Closed");
        assert_eq!(style_unselected, Theme::overlay(Role::TaskCancelled));

        let (label_selected, style_selected) = task_status("closed", true);
        assert_eq!(label_selected, "Closed");
        assert_eq!(style_selected, Theme::overlay(Role::TaskCancelledSelected));

        let mut app = render_test::app();
        app.state.background_tasks = vec![
            task("running-agent", "agent", "running"),
            task("closed-agent", "agent", "closed"),
        ];
        open_background(&mut app);
        assert_eq!(app.tasks.tab, Tab::Subagents);
        let (tx, _rx) = mpsc::channel(8);
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
            &tx,
        );
        assert!(app.tasks.show_inactive);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let list = app.tasks.list;
        let closed_row = row(buffer, list.y + 1);
        assert!(closed_row.contains("General: closed-agent"));
        assert!(closed_row.ends_with("Closed  "), "{closed_row}");
    }

    #[test]
    fn selection_and_view_are_preserved_across_running_to_closed_update() {
        let mut app = render_test::app();
        app.state.background_tasks = vec![
            task("agent-1", "agent", "running"),
            task("agent-2", "agent", "running"),
        ];
        let (tx, mut rx) = mpsc::channel(8);
        open_background(&mut app);
        assert_eq!(app.tasks.tab, Tab::Subagents);

        // Explicitly toggle inactive to ensure inactive subagents stay visible across transitions
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
            &tx,
        );
        assert!(app.tasks.show_inactive);

        // Select the second subagent (agent-2)
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            &tx,
        );
        let subagent_index = Tab::Subagents.index();
        assert_eq!(app.tasks.selected[subagent_index], 1);

        // Open/inspect the task view for agent-2
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &tx,
        );
        assert!(matches!(rx.try_recv().unwrap(), Command::ViewTask(Some(id)) if id == "agent-2"));
        assert_eq!(app.viewed_task.as_deref(), Some("agent-2"));

        // Simulate core updating agent-2 from running to closed
        let mut next = app.state.clone();
        next.background_tasks[1].status = "closed".into();
        app.update(Update::State(next));

        // The view and selection must both be preserved!
        assert_eq!(app.viewed_task.as_deref(), Some("agent-2"));
        assert_eq!(app.tasks.selected[subagent_index], 1);

        // The task remains visible in the menu entries under inactive view
        let subagent_entries = entries(&app.state, Tab::Subagents, app.tasks.show_inactive);
        assert_eq!(subagent_entries.len(), 2);
        assert_eq!(subagent_entries[1].id, "agent-2");
        assert_eq!(subagent_entries[1].status, "closed");
    }

    #[test]
    fn closed_subagent_enter_inspects_and_delete_does_not_repeat_cancel() {
        let mut app = render_test::app();
        app.state.background_tasks = vec![
            task("closed-agent", "agent", "closed"),
            task("running-agent", "agent", "running"),
        ];
        let (tx, mut rx) = mpsc::channel(8);
        open_background(&mut app);
        assert_eq!(app.tasks.tab, Tab::Subagents);
        // Default active-only filter hides closed-agent; only running-agent is visible
        assert!(!app.tasks.show_inactive);
        assert_eq!(entries(&app.state, Tab::Subagents, false).len(), 1);
        assert_eq!(
            entries(&app.state, Tab::Subagents, false)[0].id,
            "running-agent"
        );

        // Explicitly toggle inactive with Ctrl+A to reveal closed-agent
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
            &tx,
        );
        assert!(app.tasks.show_inactive);
        assert_eq!(entries(&app.state, Tab::Subagents, true).len(), 2);
        // Toggling preserves the running task's identity; select the newly
        // revealed closed task explicitly before inspecting it.
        assert_eq!(app.tasks.selected[Tab::Subagents.index()], 1);
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
            &tx,
        );
        assert_eq!(app.tasks.selected[Tab::Subagents.index()], 0);

        // Enter on closed agent opens/inspects transcript
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &tx,
        );
        assert!(
            matches!(rx.try_recv().unwrap(), Command::ViewTask(Some(id)) if id == "closed-agent")
        );
        assert!(rx.try_recv().is_err());

        // Delete key on closed agent must NOT send CancelTask
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE),
            &tx,
        );
        assert!(rx.try_recv().is_err());

        // Move to running-agent and verify Delete still cancels running agents
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            &tx,
        );
        assert_eq!(app.tasks.selected[Tab::Subagents.index()], 1);

        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE),
            &tx,
        );
        assert!(matches!(rx.try_recv().unwrap(), Command::CancelTask(id) if id == "running-agent"));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn closed_only_subagents_do_not_automatically_show_inactive_until_ctrl_a() {
        let mut app = render_test::app();
        app.state.background_tasks = vec![
            task("closed-1", "agent", "closed"),
            task("closed-2", "agent", "closed"),
        ];
        let (tx, mut rx) = mpsc::channel(8);
        open_background(&mut app);
        // Tab lands on Subagents because subagent tasks exist
        assert_eq!(app.tasks.tab, Tab::Subagents);
        // Inactive subagents are NOT automatically enabled even when closed-only
        assert!(!app.tasks.show_inactive);
        // List is empty by default under active filter
        assert!(entries(&app.state, Tab::Subagents, app.tasks.show_inactive).is_empty());

        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let buffer = terminal.backend().buffer();
        // UI renders "No entries" placeholder
        let list_row = row(buffer, app.tasks.list.y);
        assert!(list_row.contains("No entries"), "{list_row}");

        // Explicit Ctrl+A toggles inactive to true
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
            &tx,
        );
        assert!(app.tasks.show_inactive);
        assert_eq!(
            entries(&app.state, Tab::Subagents, app.tasks.show_inactive).len(),
            2
        );

        // Enter opens the selected closed subagent
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &tx,
        );
        assert!(matches!(rx.try_recv().unwrap(), Command::ViewTask(Some(id)) if id == "closed-1"));

        // Pressing Ctrl+A again toggles inactive back to false
        keyboard::handle(
            &mut app,
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
            &tx,
        );
        assert!(!app.tasks.show_inactive);
        assert!(entries(&app.state, Tab::Subagents, app.tasks.show_inactive).is_empty());
    }

    #[test]
    fn collaboration_summary_distinguishes_acceptance_from_worker_completion() {
        let mut app = render_test::app();
        assert_eq!(summary(&app), None);
        app.state.collaboration = Some(serde_json::json!({"tasks":[
            {"status":"accepted"}, {"status":"submitted"}, {"status":"running"},
            {"status":"blocked"}, {"status":"failed"}, {"status":"interrupted"}
        ]}));
        assert_eq!(
            summary(&app).as_deref(),
            Some("[+] 1/6 accepted, 3 blocked")
        );
        app.state.background_tasks = vec![task("worker", "agent", "running")];
        assert_eq!(
            summary(&app).as_deref(),
            Some("[+] 1 background task | 1/6 accepted, 3 blocked")
        );
        app.queue.expanded = true;
        assert!(summary(&app).unwrap().starts_with("[-]"));
    }

    #[test]
    fn pwsh_background_tasks_are_classified_as_shell() {
        let mut app = render_test::app();
        app.state.background_tasks = vec![
            task("ps-run", "pwsh", "running"),
            task("sh-done", "bash", "completed"),
        ];
        open_background(&mut app);
        assert_eq!(app.tasks.tab, Tab::Shell);
        let shell_tasks = entries(&app.state, Tab::Shell, false);
        assert_eq!(shell_tasks.len(), 1);
        assert_eq!(shell_tasks[0].id, "ps-run");
        let all_shell = entries(&app.state, Tab::Shell, true);
        assert_eq!(all_shell.len(), 2);
    }
}
