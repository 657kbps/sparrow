use super::{
    Action, App, Command, Update, render,
    render_test::{app, edge_symbol},
    theme::Theme,
};
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

fn press(app: &mut App, tx: &mpsc::Sender<Command>, code: KeyCode, modifiers: KeyModifiers) {
    assert!(!app.handle(Event::Key(KeyEvent::new(code, modifiers)), tx));
}

fn queue(app: &mut App, tx: &mpsc::Sender<Command>, text: &str) {
    app.editor.insert_str(text);
    press(app, tx, KeyCode::Enter, KeyModifiers::NONE);
}

fn open(app: &mut App, tx: &mpsc::Sender<Command>) {
    press(app, tx, KeyCode::Char('o'), KeyModifiers::CONTROL);
    assert!(app.queue.expanded);
}

fn row(buffer: &Buffer, y: u16) -> String {
    (0..buffer.area.width)
        .map(|x| buffer[(x, y)].symbol())
        .collect()
}

fn assert_blank(buffer: &Buffer, y: u16) {
    assert!(row(buffer, y).trim().is_empty());
    for x in 0..buffer.area.width {
        assert_eq!(buffer[(x, y)].bg, Theme::text().bg.unwrap());
    }
}

#[test]
fn queue_heading_counts_singular_messages_and_shows_minus_while_open() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    queue(&mut app, &tx, "one");
    assert_eq!(app.queue.heading(), "[+] 1 queued message");
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let draw = |terminal: &mut Terminal<TestBackend>, app: &mut App| {
        terminal.draw(|frame| render::render(frame, app)).unwrap();
    };
    draw(&mut terminal, &mut app);
    let band = app.queue.heading_area;
    assert!(row(terminal.backend().buffer(), band.y).contains("[+] 1 queued message"));
    queue(&mut app, &tx, "two");
    assert_eq!(app.queue.heading(), "[+] 2 queued messages");
    open(&mut app, &tx);
    assert_eq!(app.queue.heading(), "[-] 2 queued messages");
    draw(&mut terminal, &mut app);
    assert!(terminal.backend().buffer().content.chunks(80).any(|cells| {
        cells
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>()
            .contains("[-] 2 queued messages")
    }));
    press(&mut app, &tx, KeyCode::Char('o'), KeyModifiers::CONTROL);
    assert!(!app.queue.expanded);
    assert_eq!(app.queue.heading(), "[+] 2 queued messages");
}

#[test]
fn busy_input_queues_fifo_and_waits_for_the_entire_task_and_acknowledgement() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    queue(&mut app, &tx, "first");
    queue(&mut app, &tx, "second");
    app.editor.insert_str("unfinished draft");
    app.drain_queue(&tx);
    assert!(rx.try_recv().is_err());
    let mut idle = app.state.clone();
    idle.busy = false;
    app.update(Update::State(idle.clone()));
    app.drain_queue(&tx);
    assert!(
        matches!(rx.try_recv().unwrap(), Command::QueuedPrompt { text, steer: false } if text == "first")
    );
    app.update(Update::State(idle.clone()));
    app.drain_queue(&tx);
    assert!(rx.try_recv().is_err());
    let mut running = idle.clone();
    running.busy = true;
    app.update(Update::Applied(Action::QueuedPrompt, running));
    assert_eq!(app.editor.expanded_text(), "unfinished draft");
    app.drain_queue(&tx);
    assert!(rx.try_recv().is_err());
    app.update(Update::State(idle));
    app.drain_queue(&tx);
    assert!(
        matches!(rx.try_recv().unwrap(), Command::QueuedPrompt { text, steer: false } if text == "second")
    );
}

#[test]
fn fast_idle_acknowledgement_drains_next_without_erasing_the_draft() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    queue(&mut app, &tx, "first");
    queue(&mut app, &tx, "second");
    app.state.busy = false;
    app.drain_queue(&tx);
    rx.try_recv().unwrap();
    app.editor.insert_str("draft");
    app.update(Update::Applied(Action::QueuedPrompt, app.state.clone()));
    app.drain_queue(&tx);
    assert!(
        matches!(rx.try_recv().unwrap(), Command::QueuedPrompt { text, steer: false } if text == "second")
    );
    assert_eq!(app.editor.expanded_text(), "draft");
}

#[test]
fn alt_enter_steers_selected_message_without_consuming_the_head_or_input() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    queue(&mut app, &tx, "first");
    queue(&mut app, &tx, "second");
    app.editor.insert_str("draft");
    open(&mut app, &tx);
    press(&mut app, &tx, KeyCode::Down, KeyModifiers::NONE);
    // The old shortcut no longer steers or enters edit mode.
    press(&mut app, &tx, KeyCode::Enter, KeyModifiers::CONTROL);
    assert!(rx.try_recv().is_err());
    assert!(app.queue.editing.is_none());
    assert_eq!(app.queue.messages.len(), 2);
    press(&mut app, &tx, KeyCode::Enter, KeyModifiers::ALT);
    assert!(
        matches!(rx.try_recv().unwrap(), Command::QueuedPrompt { text, steer: true } if text == "second")
    );
    assert_eq!(app.queue.messages[0].expanded_text(), "first");
    app.update(Update::Applied(Action::QueuedPrompt, app.state.clone()));
    assert_eq!(app.editor.expanded_text(), "draft");
}

#[test]
fn editing_keeps_the_queued_list_above_the_draft_with_a_top_half_block() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    queue(&mut app, &tx, "first");
    queue(&mut app, &tx, "second");
    open(&mut app, &tx);
    press(&mut app, &tx, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.queue.editing, Some(0));
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let popup = super::tasks::popup(&app);
    let layout = super::input::InputLayout::new(terminal.backend().buffer().area, 1, false);
    let buffer = terminal.backend().buffer();
    // The list ends where the input panel starts and opens through a half-block
    // row against the transcript, like the non-editing queue menu.
    assert_eq!(popup.bottom(), layout.panel.y);
    assert_eq!(app.tasks.opening, Some(popup.y - 1));
    for x in 0..80 {
        assert_eq!(buffer[(x, popup.y - 1)].symbol(), edge_symbol("▄"));
        assert_eq!(buffer[(x, popup.y - 1)].fg, Theme::panel().bg.unwrap());
        assert_eq!(buffer[(x, popup.y - 1)].bg, Theme::text().bg.unwrap());
    }
    // The transcript yields the menu rows instead of being covered by them.
    assert!(app.message_area.bottom() < popup.y - 1);
    // No closing edge separates the list from the input panel, and the editing
    // status row below owns the keys instead of the stale menu hint.
    assert!(row(buffer, popup.bottom() - 1).trim().is_empty());
    assert_eq!(
        buffer[(0, popup.bottom() - 1)].bg,
        Theme::panel().bg.unwrap()
    );
    let screen = buffer
        .content
        .chunks(80)
        .map(|cells| cells.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!screen.contains("Enter edit"), "{screen}");
    assert!(!screen.contains("Alt+Enter"), "{screen}");
    assert!(screen.contains("Enter: save"), "{screen}");
    // The picker keeps both entries while the input edits a copy of the first.
    assert_eq!(row(buffer, popup.y).trim(), "1. first");
    assert_eq!(row(buffer, popup.y + 1).trim(), "2. second");
    assert_eq!(app.editor.expanded_text(), "first");
}

#[test]
fn editing_locks_the_head_until_save_and_then_waits_one_second() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    queue(&mut app, &tx, "first");
    queue(&mut app, &tx, "second");
    app.editor.insert_str("original input");
    open(&mut app, &tx);
    press(&mut app, &tx, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.editor.expanded_text(), "first");
    app.editor.insert_str(" edited");
    app.state.busy = false;
    app.drain_queue(&tx);
    assert!(rx.try_recv().is_err());
    // Selection changes never change which draft is being edited; steer is disabled.
    press(&mut app, &tx, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(app.queue.selected, 1);
    press(&mut app, &tx, KeyCode::Enter, KeyModifiers::ALT);
    assert!(rx.try_recv().is_err());
    press(&mut app, &tx, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.queue.messages[0].expanded_text(), "first edited");
    assert_eq!(app.editor.expanded_text(), "original input");
    assert!(app.queue.editing.is_none());
    let until = app.queue.resume_at.unwrap();
    assert!(until > Instant::now() + Duration::from_millis(900));
    app.drain_queue(&tx);
    assert!(rx.try_recv().is_err());
    app.queue.resume_at = Some(Instant::now() - Duration::from_millis(1));
    app.drain_queue(&tx);
    assert!(
        matches!(rx.try_recv().unwrap(), Command::QueuedPrompt { text, steer: false } if text == "first edited")
    );
}

#[test]
fn clipboard_paste_is_available_while_editing_a_queued_message() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    queue(&mut app, &tx, "original");
    open(&mut app, &tx);
    press(&mut app, &tx, KeyCode::Enter, KeyModifiers::NONE);
    press(&mut app, &tx, KeyCode::Char('v'), KeyModifiers::CONTROL);
    assert!(app.clipboard_paste_pending);
    app.finish_clipboard_paste(Ok(super::paste::Paste::Text(" pasted".into())));
    press(&mut app, &tx, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.queue.messages[0].expanded_text(), "original pasted");
}

#[test]
fn closing_the_list_cancels_the_edit_and_restores_the_draft() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    queue(&mut app, &tx, "first");
    app.editor.insert_str("original input");
    open(&mut app, &tx);
    press(&mut app, &tx, KeyCode::Enter, KeyModifiers::NONE);
    app.editor.insert_str(" edited");
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let text = super::render_test::screen(&terminal);
    assert!(text.contains("Esc: cancel"));
    assert!(text.contains("Enter: save"));
    // Esc cancels the edit, closes the list and restores the old draft.
    press(&mut app, &tx, KeyCode::Esc, KeyModifiers::NONE);
    assert!(app.queue.editing.is_none());
    assert!(!app.queue.expanded);
    assert_eq!(app.editor.expanded_text(), "original input");
    assert_eq!(app.queue.messages[0].expanded_text(), "first");
    assert!(rx.try_recv().is_err());
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let text = super::render_test::screen(&terminal);
    assert!(!text.contains("Enter: save"));
    assert!(text.contains(&app.state.model_name));
    // Toggling the list closed with Ctrl+O cancels the same way.
    open(&mut app, &tx);
    press(&mut app, &tx, KeyCode::Enter, KeyModifiers::NONE);
    app.editor.insert_str(" again");
    press(&mut app, &tx, KeyCode::Char('o'), KeyModifiers::CONTROL);
    assert!(app.queue.editing.is_none());
    assert_eq!(app.editor.expanded_text(), "original input");
    assert_eq!(app.queue.messages[0].expanded_text(), "first");
    assert!(rx.try_recv().is_err());
}

#[test]
fn editing_a_later_message_allows_earlier_messages_and_keeps_hidden_paste_intact() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    queue(&mut app, &tx, "first");
    let long = "full pasted content\n".repeat(20);
    app.handle(Event::Paste(long.clone()), &tx);
    let marker = app.editor.lines().join("\n");
    press(&mut app, &tx, KeyCode::Enter, KeyModifiers::NONE);
    open(&mut app, &tx);
    press(&mut app, &tx, KeyCode::Down, KeyModifiers::NONE);
    press(&mut app, &tx, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.editor.lines().join("\n"), marker);
    app.state.busy = false;
    app.drain_queue(&tx);
    assert!(
        matches!(rx.try_recv().unwrap(), Command::QueuedPrompt { text, .. } if text == "first")
    );
    assert_eq!(app.queue.editing, Some(0));
    app.update(Update::Applied(Action::QueuedPrompt, app.state.clone()));
    app.drain_queue(&tx);
    assert!(rx.try_recv().is_err());
    app.editor.insert_str("extra");
    press(&mut app, &tx, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(
        app.queue.messages[0].expanded_text(),
        format!("{long}extra")
    );
}

#[test]
fn failed_selected_submission_restores_its_position_and_pauses_automatic_sends() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    queue(&mut app, &tx, "first");
    queue(&mut app, &tx, "second");
    open(&mut app, &tx);
    app.queue.select(1);
    press(&mut app, &tx, KeyCode::Enter, KeyModifiers::ALT);
    rx.try_recv().unwrap();
    app.update(Update::Error(
        Some(Action::QueuedPrompt),
        "cannot submit".into(),
    ));
    app.state.busy = false;
    app.drain_queue(&tx);
    assert!(rx.try_recv().is_err());
    assert_eq!(app.queue.messages[0].expanded_text(), "first");
    assert_eq!(app.queue.messages[1].expanded_text(), "second");

    // A fresh message starts recovery directly; the restored queue follows it.
    press(&mut app, &tx, KeyCode::Esc, KeyModifiers::NONE);
    assert!(!app.queue.expanded);
    app.editor.insert_str("recover");
    press(&mut app, &tx, KeyCode::Enter, KeyModifiers::NONE);
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::Prompt(text) if text == "recover"
    ));
    assert_eq!(app.queue.messages.len(), 2);
    let mut running = app.state.clone();
    running.busy = true;
    app.update(Update::Applied(Action::Prompt, running));
    app.drain_queue(&tx);
    assert!(rx.try_recv().is_err());
    let mut idle = app.state.clone();
    idle.busy = false;
    app.update(Update::State(idle));
    app.drain_queue(&tx);
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::QueuedPrompt { text, steer: false } if text == "first"
    ));
}

#[test]
fn failed_generation_holds_the_queue_until_a_manual_send_or_a_successful_turn() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    queue(&mut app, &tx, "first");
    queue(&mut app, &tx, "second");
    // The running turn fails: the queue must not take over by itself.
    let mut failed = app.state.clone();
    failed.busy = false;
    failed.error = Some("provider unavailable".into());
    app.update(Update::State(failed));
    app.drain_queue(&tx);
    assert!(rx.try_recv().is_err());
    // Ctrl+↑ still sends the head immediately.
    press(&mut app, &tx, KeyCode::Up, KeyModifiers::CONTROL);
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::QueuedPrompt { text, steer: true } if text == "first"
    ));
    // That manually started turn succeeds, so the rest drains.
    let mut running = app.state.clone();
    running.busy = true;
    running.error = None;
    app.update(Update::Applied(Action::QueuedPrompt, running));
    app.drain_queue(&tx);
    assert!(rx.try_recv().is_err());
    let mut idle = app.state.clone();
    idle.busy = false;
    app.update(Update::State(idle));
    app.drain_queue(&tx);
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::QueuedPrompt { text, steer: false } if text == "second"
    ));
}

#[test]
fn a_failed_turn_holds_the_queue_until_a_fresh_message_completes() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    queue(&mut app, &tx, "first");
    queue(&mut app, &tx, "second");
    let mut failed = app.state.clone();
    failed.busy = false;
    failed.error = Some("provider unavailable".into());
    app.update(Update::State(failed.clone()));
    app.drain_queue(&tx);
    assert!(rx.try_recv().is_err());
    assert_eq!(app.queue.messages.len(), 2);

    // A fresh message starts recovery directly instead of joining the queue.
    app.editor.insert_str("try again");
    press(&mut app, &tx, KeyCode::Enter, KeyModifiers::NONE);
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::Prompt(text) if text == "try again"
    ));
    assert_eq!(app.queue.messages.len(), 2);
    let mut running = failed.clone();
    running.busy = true;
    running.error = None;
    app.update(Update::Applied(Action::Prompt, running));
    app.drain_queue(&tx);
    assert!(rx.try_recv().is_err());

    // The recovery turn succeeds, so the held queue follows it automatically.
    let mut idle = failed;
    idle.busy = false;
    idle.error = None;
    app.update(Update::State(idle));
    app.drain_queue(&tx);
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::QueuedPrompt { text, steer: false } if text == "first"
    ));
}

#[test]
fn a_successful_turn_resumes_a_queue_paused_by_a_rejected_submission() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    queue(&mut app, &tx, "queued");
    app.state.busy = false;
    // /compact is sent while the queue waits, and its rejection must not let the
    // queue drain by itself.
    app.editor.insert_str("/compact");
    press(&mut app, &tx, KeyCode::Enter, KeyModifiers::NONE);
    assert!(matches!(rx.try_recv().unwrap(), Command::Compact));
    app.update(Update::Error(
        Some(Action::Compact),
        "No conversation to compact".into(),
    ));
    app.drain_queue(&tx);
    assert!(rx.try_recv().is_err());
    // The next turn completes successfully, so the queue continues.
    let mut running = app.state.clone();
    running.busy = true;
    app.update(Update::Applied(Action::Compact, running));
    let mut idle = app.state.clone();
    idle.busy = false;
    app.update(Update::State(idle));
    app.drain_queue(&tx);
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::QueuedPrompt { text, steer: false } if text == "queued"
    ));
}

#[test]
fn full_command_channel_keeps_the_queued_message_and_sessions_clear_the_queue() {
    let (tx, _rx) = mpsc::channel(1);
    tx.try_send(Command::CycleModel).unwrap();
    let mut app = app();
    app.state.busy = true;
    queue(&mut app, &tx, "first");
    app.state.busy = false;
    app.drain_queue(&tx);
    assert_eq!(app.queue.messages[0].expanded_text(), "first");
    assert!(!app.pending_prompt);
    app.update(Update::State(app.state.clone()));
    assert_eq!(app.queue.messages.len(), 1);
    app.update(Update::Applied(Action::Session, app.state.clone()));
    assert!(app.queue.messages.is_empty());
}

#[test]
fn queue_list_replaces_history_navigation_and_can_steer_during_generation() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    queue(&mut app, &tx, "skip this tool");
    app.editor.insert_str("draft");
    open(&mut app, &tx);
    press(&mut app, &tx, KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(app.editor.expanded_text(), "draft");
    press(&mut app, &tx, KeyCode::Enter, KeyModifiers::ALT);
    assert!(
        matches!(rx.try_recv().unwrap(), Command::QueuedPrompt { text, steer: true } if text == "skip this tool")
    );
}

#[test]
fn working_and_collapsed_queue_share_a_band_with_blank_rows_and_click_to_open() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    app.state.items = vec![
        serde_json::from_value(serde_json::json!({
            "kind": "assistant",
            // Taller than the viewport, so the transcript is anchored to its bottom.
            "text": format!("{}end-marker", "word ".repeat(400))
        }))
        .unwrap(),
    ];
    for index in 1..=6 {
        queue(&mut app, &tx, &format!("message {index}\nsecond line"));
    }
    app.editor.insert_str("draft input");
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let band = app.queue.heading_area;
    let buffer = terminal.backend().buffer();
    // The band follows the viewport directly: the only blank row above it is the
    // one the last message block already ends with, not an extra reserved row.
    assert_eq!(band.y, app.message_area.bottom());
    assert_eq!(band.right(), 78);
    assert_blank(buffer, band.y - 1);
    assert_blank(buffer, band.y + 1);
    // Taller than the viewport, so the last wrapped row sits two rows above the
    // band: one blank row from the message block, then the band itself.
    assert!(row(buffer, band.y - 2).contains("end-marker"));
    assert!(row(buffer, band.y).ends_with("[+] 6 queued messages  "));
    assert!(row(buffer, band.y).contains("..."));
    let summary_style = Theme::style(super::theme::Role::TaskSummary);
    assert_eq!(buffer[(band.x, band.y)].fg, summary_style.fg.unwrap());
    assert_eq!(buffer[(band.x, band.y)].bg, summary_style.bg.unwrap());
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.handle(
            Event::Mouse(MouseEvent {
                kind,
                column: band.x,
                row: band.y,
                modifiers: KeyModifiers::NONE,
            }),
            &tx,
        );
    }
    assert!(app.queue.expanded);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let list = app.queue.list_area;
    assert_eq!(list.height, 6);
    for index in 0..6 {
        assert_eq!(
            row(buffer, list.y + index).trim(),
            format!("{}. message {} second line", index + 1, index + 1)
        );
    }
    assert!(buffer.content.chunks(80).any(|cells| {
        cells
            .iter()
            .map(|c| c.symbol())
            .collect::<String>()
            .contains("Alt+Enter")
    }));
    assert!(!buffer.content.chunks(80).any(|cells| {
        cells
            .iter()
            .map(|c| c.symbol())
            .collect::<String>()
            .contains(&app.state.model_name)
    }));
    press(&mut app, &tx, KeyCode::Enter, KeyModifiers::NONE);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(terminal.backend().buffer().content.chunks(80).any(|cells| {
        cells
            .iter()
            .map(|c| c.symbol())
            .collect::<String>()
            .contains("Enter: save")
    }));
}

#[test]
fn queued_candidates_match_slash_menu_chrome_and_move_the_full_row_highlight() {
    let (tx, _rx) = mpsc::channel(8);
    let mut slash_app = app();
    slash_app.editor.insert_str("/");
    let mut slash_terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    slash_terminal
        .draw(|frame| render::render(frame, &mut slash_app))
        .unwrap();
    let slash_area = super::slash::popup(&slash_app);
    let slash_buffer = slash_terminal.backend().buffer();

    let mut app = app();
    app.state.busy = true;
    queue(&mut app, &tx, "first");
    queue(&mut app, &tx, "second");
    open(&mut app, &tx);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let list = app.queue.list_area;
    let popup = super::tasks::popup(&app);
    let buffer = terminal.backend().buffer();
    // The row the band keeps above the container is the half-block row that opens
    // it, like the candidate menu's own top edge.
    for x in 0..80 {
        assert_eq!(buffer[(x, popup.y - 1)].symbol(), edge_symbol("▄"));
        assert_eq!(
            buffer[(x, popup.y - 1)].fg,
            slash_buffer[(x, slash_area.y)].fg
        );
        assert_eq!(
            buffer[(x, popup.y - 1)].bg,
            slash_buffer[(x, slash_area.y)].bg
        );
    }
    // The container starts directly with the selected entry on the picker's own
    // surface, with no full-height row between its half-block edge and the list.
    for x in 0..80 {
        assert_eq!(
            buffer[(x, popup.y)].bg,
            slash_buffer[(x, slash_area.y + 2)].bg
        );
        assert_eq!(buffer[(x, popup.y + 1)].bg, Theme::panel().bg.unwrap());
    }
    // Its last row is the input panel's own half-block blend row.
    for x in 0..80 {
        assert_eq!(buffer[(x, popup.bottom() - 1)].symbol(), edge_symbol("▀"));
        assert_eq!(
            buffer[(x, popup.bottom() - 1)].fg,
            Theme::panel().bg.unwrap()
        );
        assert_eq!(
            buffer[(x, popup.bottom() - 1)].bg,
            Theme::text().bg.unwrap()
        );
    }
    // List rows keep the same padding and full-width row colors as the slash menu.
    for x in 0..80 {
        for offset in 0..2 {
            assert_eq!(
                buffer[(x, list.y + offset)].bg,
                slash_buffer[(x, slash_area.y + 1 + offset)].bg
            );
            if offset == 0 {
                assert_eq!(
                    buffer[(x, list.y + offset)].fg,
                    slash_buffer[(x, slash_area.y + 1 + offset)].fg
                );
            }
        }
    }
    assert!(
        buffer[(2, list.y)]
            .modifier
            .contains(ratatui::style::Modifier::BOLD)
    );
    press(&mut app, &tx, KeyCode::Down, KeyModifiers::NONE);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let buffer = terminal.backend().buffer();
    for x in 0..80 {
        assert_eq!(buffer[(x, list.y)].bg, Theme::panel().bg.unwrap());
        assert_eq!(buffer[(x, list.y + 1)].bg, Theme::selected().bg.unwrap());
        assert_eq!(buffer[(x, list.y + 1)].fg, Theme::selected().fg.unwrap());
    }
    // Clicking uses entry coordinates, not the decorative edge row.
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.handle(
            Event::Mouse(MouseEvent {
                kind,
                column: 2,
                row: list.y,
                modifiers: KeyModifiers::NONE,
            }),
            &tx,
        );
    }
    assert_eq!(app.queue.selected, 0);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(
        terminal.backend().buffer()[(0, list.y)].bg,
        Theme::selected().bg.unwrap()
    );
    assert!(app.clipboard.is_none());
}

#[test]
fn lists_scroll_to_every_message_and_remain_safe_on_tiny_terminals() {
    let (tx, _rx) = mpsc::channel(32);
    let mut app = app();
    app.state.busy = true;
    for index in 1..=20 {
        queue(
            &mut app,
            &tx,
            &format!("message {index} {}", "很长的消息".repeat(20)),
        );
    }
    open(&mut app, &tx);
    app.queue.select(19);
    for width in [1, 4, 20, 80] {
        for height in [1, 4, 8, 24] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| render::render(frame, &mut app))
                .unwrap();
        }
    }
    let mut terminal = Terminal::new(TestBackend::new(20, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let list = app.queue.list_area;
    let buffer = terminal.backend().buffer();
    assert!(row(buffer, list.bottom() - 1).trim().starts_with("20. "));
    assert!(row(buffer, list.bottom() - 1).trim().ends_with("..."));
    assert_eq!(
        buffer[(2, list.bottom() - 1)].fg,
        Theme::selected().fg.unwrap()
    );
    assert_eq!(
        buffer[(2, list.bottom() - 1)].bg,
        Theme::selected().bg.unwrap()
    );
}

#[test]
fn idle_empty_queue_reserves_no_band_and_empty_input_is_not_queued() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let layout = super::input::InputLayout::new(terminal.backend().buffer().area, 1, app.welcome());
    assert_eq!(app.message_area, layout.transcript);
    app.state.busy = true;
    queue(&mut app, &tx, " \n ");
    assert!(app.queue.messages.is_empty());
    assert!(rx.try_recv().is_err());
}

#[test]
fn escape_with_queued_messages_holds_them_until_the_user_sends_again() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    queue(&mut app, &tx, "first");
    queue(&mut app, &tx, "second");
    press(&mut app, &tx, KeyCode::Esc, KeyModifiers::NONE);
    // The abort is deferred to rule out a double press opening the rewind picker.
    app.tick(std::time::Instant::now() + super::rewind::TAP_WINDOW, &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::Cancel));
    assert!(app.working.is_aborted());
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let draw = |terminal: &mut Terminal<TestBackend>, app: &mut App| {
        terminal.draw(|frame| render::render(frame, app)).unwrap();
    };
    draw(&mut terminal, &mut app);
    let screen = |terminal: &Terminal<TestBackend>| {
        terminal
            .backend()
            .buffer()
            .content
            .chunks(80)
            .map(|cells| cells.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
    };
    assert!(screen(&terminal).iter().any(|row| row.contains("Aborted")));
    assert!(
        screen(&terminal)
            .iter()
            .any(|row| row.contains("[+] 2 queued messages"))
    );
    // The cancelled turn ends, but the held queue does not start a new turn.
    let mut idle = app.state.clone();
    idle.busy = false;
    app.update(Update::Applied(Action::Cancel, idle.clone()));
    app.drain_queue(&tx);
    assert!(rx.try_recv().is_err());
    assert_eq!(app.queue.messages.len(), 2);
    // Ctrl+Up is the explicit send. The remaining message waits for that turn.
    press(&mut app, &tx, KeyCode::Up, KeyModifiers::CONTROL);
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::QueuedPrompt { text, steer: true } if text == "first"
    ));
    assert!(!app.working.is_aborted());
    let mut running = idle.clone();
    running.busy = true;
    app.update(Update::Applied(Action::QueuedPrompt, running));
    app.drain_queue(&tx);
    assert!(rx.try_recv().is_err());
    app.update(Update::State(idle));
    app.drain_queue(&tx);
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::QueuedPrompt { text, steer: false } if text == "second"
    ));
}

#[test]
fn a_held_queue_resumes_only_after_a_user_started_turn_completes() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    queue(&mut app, &tx, "first");
    queue(&mut app, &tx, "second");
    press(&mut app, &tx, KeyCode::Esc, KeyModifiers::NONE);
    app.tick(std::time::Instant::now() + super::rewind::TAP_WINDOW, &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::Cancel));
    let mut idle = app.state.clone();
    idle.busy = false;
    // A state poll may report the idle cancellation before its acknowledgement;
    // neither may release the hold.
    app.update(Update::State(idle.clone()));
    app.drain_queue(&tx);
    assert!(rx.try_recv().is_err());

    // A fresh prompt is sent directly instead of joining the held queue.
    app.editor.insert_str("resume the conversation");
    press(&mut app, &tx, KeyCode::Enter, KeyModifiers::NONE);
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::Prompt(text) if text == "resume the conversation"
    ));
    assert_eq!(app.queue.messages.len(), 2);
    let mut running = idle.clone();
    running.busy = true;
    app.update(Update::Applied(Action::Prompt, running));
    app.drain_queue(&tx);
    assert!(rx.try_recv().is_err());

    // That turn completes, so the held queue follows it automatically.
    app.update(Update::State(idle));
    app.drain_queue(&tx);
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::QueuedPrompt { text, steer: false } if text == "first"
    ));
}

#[test]
fn closing_tasks_menu_keeps_the_transcript_tail() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    // Fill transcript with enough items to exceed viewport height.
    app.state.items = vec![
        serde_json::from_value(serde_json::json!({
            "kind": "assistant",
            "text": format!("{}end-marker", "word ".repeat(400))
        }))
        .unwrap(),
    ];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();

    // Open tasks menu with Ctrl+O.
    open(&mut app, &tx);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();

    // Close tasks menu with Ctrl+O.
    press(&mut app, &tx, KeyCode::Char('o'), KeyModifiers::CONTROL);
    assert!(!app.queue.expanded);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let buffer = terminal.backend().buffer();
    assert!(row(buffer, app.message_area.bottom() - 2).contains("end-marker"));

    // Open again and close with Esc.
    open(&mut app, &tx);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    press(&mut app, &tx, KeyCode::Esc, KeyModifiers::NONE);
    assert!(!app.queue.expanded);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(row(terminal.backend().buffer(), app.message_area.bottom() - 2).contains("end-marker"));
}

#[test]
fn finishing_a_turn_reclaims_the_band_rows_under_the_tasks_menu() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    app.state.items = vec![
        serde_json::from_value(serde_json::json!({
            "kind": "assistant",
            "text": format!("{}end-marker", "word ".repeat(400))
        }))
        .unwrap(),
    ];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let running_area = app.message_area;

    // Open and close tasks menu while busy.
    open(&mut app, &tx);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    press(&mut app, &tx, KeyCode::Char('o'), KeyModifiers::CONTROL);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();

    // Turn completes: the band's rows return to the conversation and the tail
    // follows them to the bottom.
    let mut idle = app.state.clone();
    idle.busy = false;
    app.update(Update::State(idle));
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(app.message_area.height, running_area.height + 2);
    let buffer = terminal.backend().buffer();
    assert!(row(buffer, app.message_area.bottom() - 2).contains("end-marker"));
}

#[test]
fn queued_image_prompt_keeps_its_attachment_until_dequeued() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    app.editor.insert_str("look ");
    app.finish_clipboard_paste(Ok(super::paste::Paste::Image(super::paste::PastedImage {
        url: "data:image/png;base64,AA==".into(),
    })));
    press(&mut app, &tx, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.queue.messages.len(), 1);
    assert_eq!(app.queue.messages[0].expanded_text(), "look [image #1]");
    let mut idle = app.state.clone();
    idle.busy = false;
    app.update(Update::State(idle));
    app.drain_queue(&tx);
    let super::Command::QueuedPromptContent { content, steer } = rx.try_recv().unwrap() else {
        panic!("expected queued prompt content");
    };
    assert!(!steer);
    assert_eq!(content.text, "look [image #1]");
    assert_eq!(content.attachments.len(), 1);
    assert_eq!(
        content.attachments[0]["image_url"]["url"],
        "data:image/png;base64,AA=="
    );
}
