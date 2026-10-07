use super::{Action, App, Command, Update, render_test::app, rewind::TAP_WINDOW};
use crate::protocol::ConversationItem;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

fn press(app: &mut App, tx: &mpsc::Sender<Command>, code: KeyCode) {
    assert!(!app.handle(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), tx));
}

fn item(kind: &str, text: &str) -> ConversationItem {
    serde_json::from_value(serde_json::json!({"kind":kind,"text":text})).unwrap()
}

fn history() -> Vec<ConversationItem> {
    vec![
        item("user", "first"),
        item("assistant", "answer"),
        item("user", "second"),
        item("user", "third"),
    ]
}

/// Settle the double-tap window: a lone press's deferred abort fires here.
fn settle(app: &mut App, tx: &mpsc::Sender<Command>) {
    app.tick(Instant::now() + TAP_WINDOW + Duration::from_millis(1), tx);
}

fn draw_menu(app: &mut App, height: u16) -> Vec<String> {
    use ratatui::{Terminal, backend::TestBackend};
    let mut terminal = Terminal::new(TestBackend::new(80, height)).unwrap();
    terminal
        .draw(|frame| super::render::render(frame, app))
        .unwrap();
    let area = super::rewind::popup(app);
    assert_eq!(super::render::menu_popup(app), area);
    assert_eq!(area.bottom(), app.menu_region.bottom());
    let edge = u16::from(area.height > 1);
    (area.y + edge..area.bottom())
        .map(|y| {
            (area.x..area.right())
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
                .trim()
                .to_owned()
        })
        .collect()
}

#[test]
fn menu_shows_at_most_ten_messages_and_scrolls_the_selection_into_view() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.items = (0..12)
        .map(|index| item("user", &format!("message{index:02}")))
        .collect();
    assert!(super::rewind::open(&mut app));
    let shown = draw_menu(&mut app, 30);
    assert_eq!(super::rewind::popup(&app).height, 11);
    assert_eq!(shown.len(), 10);
    assert_eq!(shown.first().unwrap(), "message11");
    assert_eq!(shown.last().unwrap(), "message02");
    for _ in 0..11 {
        press(&mut app, &tx, KeyCode::Down);
    }
    let shown = draw_menu(&mut app, 30);
    assert_eq!(shown.first().unwrap(), "message09");
    assert_eq!(shown.last().unwrap(), "message00");
    // Wrapping to the newest message restores the first viewport.
    press(&mut app, &tx, KeyCode::Down);
    assert_eq!(draw_menu(&mut app, 30).first().unwrap(), "message11");
    press(&mut app, &tx, KeyCode::Up);
    assert_eq!(draw_menu(&mut app, 30).last().unwrap(), "message00");
    press(&mut app, &tx, KeyCode::Enter);
    assert_eq!(app.editor.lines(), &["message00"]);
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::Rewind { index: 0 }
    ));
}

#[test]
fn menu_shrinks_to_the_available_height_and_keeps_the_selection_visible() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    app.state.items = (0..12)
        .map(|index| item("user", &format!("message{index:02}")))
        .collect();
    assert!(super::rewind::open(&mut app));
    for _ in 0..11 {
        press(&mut app, &tx, KeyCode::Down);
    }
    let shown = draw_menu(&mut app, 8);
    assert!(app.menu_region.height < 11);
    assert_eq!(super::rewind::popup(&app).height, app.menu_region.height);
    assert_eq!(shown.last().unwrap(), "message00");
    // Growing the terminal keeps the same selected message in view.
    assert_eq!(draw_menu(&mut app, 30).last().unwrap(), "message00");
}

#[test]
fn double_escape_opens_the_picker_and_never_interrupts_generation() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.items = history();
    app.state.busy = true;
    app.working.begin(1_000);
    let start = Instant::now();
    app.escape(start);
    assert!(app.rewind.is_none());
    app.escape(start + Duration::from_millis(150));
    assert!(app.rewind.is_some());
    // The gesture must not abort now, nor once the window has passed.
    assert!(rx.try_recv().is_err());
    settle(&mut app, &tx);
    assert!(rx.try_recv().is_err());
    assert!(!app.working.is_aborted());
}

#[test]
fn a_lone_escape_defers_the_abort_until_the_double_tap_window_passes() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.items = history();
    app.state.busy = true;
    app.working.begin(1_000);
    let start = Instant::now();
    app.escape(start);
    // Nothing interrupts before the window leaves room for a second press.
    assert!(rx.try_recv().is_err());
    assert!(!app.working.is_aborted());
    app.tick(start + TAP_WINDOW - Duration::from_millis(1), &tx);
    assert!(rx.try_recv().is_err());
    app.tick(start + TAP_WINDOW, &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::Cancel));
    assert!(app.working.is_aborted());
    // A fresh gesture right after still opens the picker instead of aborting.
    app.escape(start + TAP_WINDOW);
    app.escape(start + TAP_WINDOW + Duration::from_millis(150));
    assert!(app.rewind.is_some());
    assert!(rx.try_recv().is_err());
}

#[test]
fn deferred_escape_does_not_cancel_the_next_queued_turn() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    app.editor.insert_str("next task");
    press(&mut app, &tx, KeyCode::Enter);
    let start = Instant::now();
    app.escape(start);
    let mut idle = app.state.clone();
    idle.busy = false;
    app.update(Update::State(idle.clone()));
    app.drain_queue(&tx);
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::QueuedPrompt { text, steer: false } if text == "next task"
    ));
    idle.busy = true;
    app.update(Update::Applied(Action::QueuedPrompt, idle));
    app.tick(start + TAP_WINDOW, &tx);
    assert!(rx.try_recv().is_err());
    assert!(!app.working.is_aborted());
}

#[test]
fn starting_a_replacement_turn_disarms_the_old_escape() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    let start = Instant::now();
    app.escape(start);
    app.editor.insert_str("replacement task");
    assert!(!app.handle(
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)),
        &tx,
    ));
    assert!(matches!(rx.try_recv().unwrap(), Command::Steer(_)));
    let running = app.state.clone();
    app.update(Update::Applied(Action::Prompt, running));
    app.tick(start + TAP_WINDOW, &tx);
    assert!(rx.try_recv().is_err());
    assert!(!app.working.is_aborted());
}

#[test]
fn switching_sessions_disarms_the_old_escape() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    let start = Instant::now();
    app.escape(start);
    let mut next = app.state.clone();
    next.session_id = "another session".into();
    app.update(Update::State(next));
    app.tick(start + TAP_WINDOW, &tx);
    assert!(rx.try_recv().is_err());
    assert!(!app.working.is_aborted());
}

#[test]
fn escape_during_submission_still_cancels_the_acknowledged_turn() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.editor.insert_str("new task");
    press(&mut app, &tx, KeyCode::Enter);
    assert!(matches!(rx.try_recv().unwrap(), Command::Prompt(_)));
    let start = Instant::now();
    app.escape(start);
    let mut running = app.state.clone();
    running.busy = true;
    app.update(Update::Applied(Action::Prompt, running));
    app.tick(start + TAP_WINDOW, &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::Cancel));
}

#[test]
fn rewind_command_selects_the_message_fills_the_input_and_sends_its_index() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.items = history();
    app.editor.insert_str("/rewind");
    press(&mut app, &tx, KeyCode::Enter);
    // The command is consumed and the picker opens on the newest message.
    assert!(app.rewind.is_some());
    assert_eq!(app.editor.lines().join("\n"), "");
    // Entries run newest first, so one step down is the second message.
    press(&mut app, &tx, KeyCode::Down);
    press(&mut app, &tx, KeyCode::Enter);
    assert!(app.rewind.is_none());
    assert_eq!(app.editor.lines().join("\n"), "second");
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::Rewind { index: 1 }
    ));
}

#[test]
fn escape_closes_the_picker_without_cancelling_or_touching_the_draft() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.items = history();
    app.state.busy = true;
    app.editor.insert_str("draft");
    let start = Instant::now();
    app.escape(start);
    app.escape(start + Duration::from_millis(150));
    assert!(app.rewind.is_some());
    press(&mut app, &tx, KeyCode::Esc);
    assert!(app.rewind.is_none());
    assert_eq!(app.editor.lines().join("\n"), "draft");
    settle(&mut app, &tx);
    assert!(rx.try_recv().is_err());
}

#[test]
fn the_picker_is_modal_and_refuses_before_any_message_was_sent() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    let start = Instant::now();
    app.escape(start);
    app.escape(start + Duration::from_millis(150));
    // Nothing was sent yet, so there is no message to rewind to.
    assert!(app.rewind.is_none());
    assert!(rx.try_recv().is_err());
    app.state.items = history();
    app.escape(start + Duration::from_millis(300));
    app.escape(start + Duration::from_millis(450));
    assert!(app.rewind.is_some());
    // Typing must not refill the draft the picker would replace on selection.
    press(&mut app, &tx, KeyCode::Char('x'));
    assert_eq!(app.editor.lines().join("\n"), "");
    press(&mut app, &tx, KeyCode::Esc);
    assert!(app.rewind.is_none());
}

#[test]
fn rewound_updates_keep_the_filled_message_and_skip_the_completion_notice() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.items = history();
    app.state.busy = true;
    app.working.begin(1_000);
    let start = Instant::now();
    app.escape(start);
    app.escape(start + Duration::from_millis(150));
    press(&mut app, &tx, KeyCode::Enter);
    assert_eq!(app.editor.lines().join("\n"), "third");
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::Rewind { index: 2 }
    ));
    let mut rewound = app.state.clone();
    rewound.busy = false;
    rewound.items.clear();
    app.update(Update::Applied(Action::Rewind, rewound));
    // The filled message stays; the cancelled turn is not announced as done.
    assert_eq!(app.editor.lines().join("\n"), "third");
    assert!(app.rewind.is_none());
    assert!(app.notifications.is_empty());
    settle(&mut app, &tx);
    assert!(rx.try_recv().is_err());
}
