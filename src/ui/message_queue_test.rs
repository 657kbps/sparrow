use super::{Action, App, Command, Update, render, render_test::app, theme::Theme};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer, style::Color};
use tokio::sync::mpsc;

fn press(app: &mut App, tx: &mpsc::Sender<Command>, code: KeyCode, modifiers: KeyModifiers) {
    assert!(!app.handle(Event::Key(KeyEvent::new(code, modifiers)), tx));
}

fn queue(app: &mut App, tx: &mpsc::Sender<Command>, text: &str) {
    app.editor.insert_str(text);
    press(app, tx, KeyCode::Enter, KeyModifiers::NONE);
}

fn assert_blank_rows(buffer: &Buffer, start: u16, end: u16) {
    for y in start..end {
        for x in buffer.area.x..buffer.area.right() {
            assert_eq!(buffer[(x, y)].symbol(), " ", "nonblank cell at ({x}, {y})");
            assert_eq!(buffer[(x, y)].bg, Theme::text().bg.unwrap());
        }
    }
}

#[test]
fn busy_input_queues_fifo_and_waits_for_the_entire_task_to_finish() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    queue(&mut app, &tx, "first");
    queue(&mut app, &tx, "second");
    assert_eq!(app.queue.messages.len(), 2);
    assert!(app.editor.expanded_text().is_empty());
    assert!(app.diagnostics.is_empty());
    app.editor.insert_str("unfinished draft");
    // Busy includes tool execution, permission waits and automatic compaction.
    app.drain_queue(&tx);
    assert!(rx.try_recv().is_err());
    let mut idle = app.state.clone();
    idle.busy = false;
    app.update(Update::State(idle.clone()));
    app.drain_queue(&tx);
    assert!(
        matches!(rx.try_recv().unwrap(), Command::QueuedPrompt { text, steer: false } if text == "first")
    );
    app.drain_queue(&tx);
    assert!(rx.try_recv().is_err());
    // Even an idle poll before the submission acknowledgement cannot send twice.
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
    assert!(app.queue.messages.is_empty());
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
fn alt_enter_steers_without_consuming_other_queued_messages() {
    for busy in [false, true] {
        let (tx, mut rx) = mpsc::channel(8);
        let mut app = app();
        app.state.busy = true;
        queue(&mut app, &tx, "queued");
        app.state.busy = busy;
        app.editor.insert_str("steering");
        press(&mut app, &tx, KeyCode::Enter, KeyModifiers::ALT);
        assert!(matches!(rx.try_recv().unwrap(), Command::Steer(text) if text == "steering"));
        assert_eq!(app.queue.messages.len(), 1);
        press(&mut app, &tx, KeyCode::Enter, KeyModifiers::ALT);
        assert!(rx.try_recv().is_err());
        app.update(Update::Applied(Action::Prompt, app.state.clone()));
        assert!(app.editor.expanded_text().is_empty());
        assert_eq!(app.queue.messages[0].expanded_text(), "queued");
    }
}

#[test]
fn ctrl_up_steers_first_and_ctrl_down_restores_last_with_hidden_paste_intact() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    queue(&mut app, &tx, "first");
    let long = "full pasted content\n".repeat(20);
    app.handle(Event::Paste(long.clone()), &tx);
    let marker = app.editor.lines().join("\n");
    press(&mut app, &tx, KeyCode::Enter, KeyModifiers::NONE);
    app.editor.insert_str("overwrite me");
    press(&mut app, &tx, KeyCode::Down, KeyModifiers::CONTROL);
    assert_eq!(app.editor.expanded_text(), long);
    assert_eq!(app.editor.lines().join("\n"), marker);
    press(&mut app, &tx, KeyCode::Up, KeyModifiers::CONTROL);
    assert!(
        matches!(rx.try_recv().unwrap(), Command::QueuedPrompt { text, steer: true } if text == "first")
    );
    app.update(Update::Applied(Action::QueuedPrompt, app.state.clone()));
    assert_eq!(app.editor.expanded_text(), long);
    press(&mut app, &tx, KeyCode::Down, KeyModifiers::CONTROL);
    press(&mut app, &tx, KeyCode::Up, KeyModifiers::CONTROL);
    assert!(rx.try_recv().is_err());
    assert_eq!(app.editor.expanded_text(), long);
}

#[test]
fn failed_submissions_preserve_fifo_and_pause_until_explicit_retry() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    queue(&mut app, &tx, "first");
    queue(&mut app, &tx, "second");
    app.state.busy = false;
    app.drain_queue(&tx);
    rx.try_recv().unwrap();
    app.editor.insert_str("draft");
    app.update(Update::Error(
        Some(Action::QueuedPrompt),
        "cannot submit".into(),
    ));
    app.drain_queue(&tx);
    assert!(rx.try_recv().is_err());
    assert_eq!(app.queue.messages[0].expanded_text(), "first");
    assert_eq!(app.queue.messages[1].expanded_text(), "second");
    assert_eq!(app.editor.expanded_text(), "draft");
    press(&mut app, &tx, KeyCode::Up, KeyModifiers::CONTROL);
    assert!(
        matches!(rx.try_recv().unwrap(), Command::QueuedPrompt { text, steer: true } if text == "first")
    );
}

#[test]
fn full_command_channel_keeps_the_queued_message() {
    let (tx, _rx) = mpsc::channel(1);
    tx.try_send(Command::CycleModel).ok().unwrap();
    let mut app = app();
    app.state.busy = true;
    queue(&mut app, &tx, "first");
    app.state.busy = false;
    app.drain_queue(&tx);
    assert_eq!(app.queue.messages[0].expanded_text(), "first");
    assert!(!app.pending_prompt);
}

#[test]
fn queue_clears_on_session_replacement_but_not_on_streaming_updates() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    queue(&mut app, &tx, "first");
    app.update(Update::State(app.state.clone()));
    assert_eq!(app.queue.messages.len(), 1);
    app.update(Update::Applied(Action::Session, app.state.clone()));
    assert!(app.queue.messages.is_empty());
    queue(&mut app, &tx, "second");
    let mut other = app.state.clone();
    other.session_id = "other".into();
    app.update(Update::State(other));
    assert!(app.queue.messages.is_empty());
}

#[test]
fn ctrl_up_can_steer_a_task_waiting_for_tool_permission() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    queue(&mut app, &tx, "skip this tool");
    app.state.permission_request = Some(
        serde_json::from_value(serde_json::json!({
            "id": "permission", "tool": "bash", "input": "pwd", "rules": []
        }))
        .unwrap(),
    );
    press(&mut app, &tx, KeyCode::Up, KeyModifiers::CONTROL);
    assert!(
        matches!(rx.try_recv().unwrap(), Command::QueuedPrompt { text, steer: true } if text == "skip this tool")
    );
    assert!(app.queue.messages.is_empty());
}

#[test]
fn empty_input_does_not_queue_or_steer() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    queue(&mut app, &tx, " \n ");
    press(&mut app, &tx, KeyCode::Enter, KeyModifiers::ALT);
    assert!(app.queue.messages.is_empty());
    assert!(rx.try_recv().is_err());
}

#[test]
fn queue_rendering_is_between_transcript_and_input_with_four_line_limit_and_colors() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    for index in 1..=6 {
        queue(&mut app, &tx, &format!("message {index}\nsecond line"));
    }
    app.editor.insert_str("draft input");
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let draw = |terminal: &mut Terminal<TestBackend>, app: &mut App| {
        terminal.draw(|frame| render::render(frame, app)).unwrap();
    };
    draw(&mut terminal, &mut app);
    let y = app.message_area.bottom();
    let buffer = terminal.backend().buffer();
    assert_eq!(buffer[(2, y)].symbol(), "[");
    assert_eq!(buffer[(2, y)].fg, Color::Cyan);
    let collapsed_row: String = (0..80).map(|x| buffer[(x, y)].symbol()).collect();
    assert_eq!(collapsed_row.trim(), "[+] 6 messages queued");
    assert_blank_rows(buffer, y + 1, y + 2);
    let panel = super::input::InputLayout::new(buffer.area, 1, false).panel;
    assert_eq!(panel.y, y + 2);
    press(&mut app, &tx, KeyCode::Char('o'), KeyModifiers::CONTROL);
    draw(&mut terminal, &mut app);
    let y = app.message_area.bottom() + 1;
    let buffer = terminal.backend().buffer();
    let heading_row: String = (0..80).map(|x| buffer[(x, y - 1)].symbol()).collect();
    assert_eq!(heading_row.trim(), format!("[-] {}", "-".repeat(72)));
    assert_eq!(buffer[(6, y - 1)].symbol(), "-");
    assert_eq!(buffer[(2, y - 1)].fg, Theme::muted().fg.unwrap());
    assert_blank_rows(buffer, y + 4, y + 5);
    assert_eq!(panel.y, y + 5);
    for (offset, text, color) in [
        (0, "1. message 1 second line", Color::Cyan),
        (1, "2. message 2 second line", Theme::text().fg.unwrap()),
        (2, "⋮  3 more", Color::Gray),
        (3, "6. message 6 second line", Theme::text().fg.unwrap()),
    ] {
        let row: String = (0..80).map(|x| buffer[(x, y + offset)].symbol()).collect();
        assert_eq!(row.trim_end(), format!("      {text}"));
        assert_eq!(buffer[(6, y + offset)].fg, color);
    }
    let rows: Vec<String> = buffer
        .content
        .chunks(80)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect())
        .collect();
    let input_row = rows
        .iter()
        .position(|row| row.contains("draft input"))
        .unwrap();
    assert!(input_row >= usize::from(y + 5));
    assert!(rows.iter().all(|row| !row.contains("Ctrl+O")));
    press(&mut app, &tx, KeyCode::Char('o'), KeyModifiers::CONTROL);
    assert!(!app.queue.expanded);
}

#[test]
fn queue_spacing_shrinks_on_short_terminals_without_hiding_the_input() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    queue(&mut app, &tx, "queued");
    app.editor.insert_str("draft");
    for (height, bottom_gap, transcript_rows) in [(8, 0, 1), (9, 1, 1), (10, 1, 2), (11, 1, 3)] {
        let mut terminal = Terminal::new(TestBackend::new(80, height)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let y = app.message_area.bottom();
        assert_eq!(app.message_area.height, transcript_rows);
        assert_eq!(buffer[(2, y)].symbol(), "[");
        let panel = super::input::InputLayout::new(buffer.area, 1, false).panel;
        assert_eq!(panel.y, y + 1 + bottom_gap);
        assert_blank_rows(buffer, y + 1, panel.y);
        assert!(buffer.content.iter().any(|cell| cell.symbol() == "d"));
    }
}

#[test]
fn empty_queue_does_not_reserve_spacing_and_long_previews_end_with_ellipsis() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    let mut terminal = Terminal::new(TestBackend::new(20, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let layout = super::input::InputLayout::new(terminal.backend().buffer().area, 1, app.welcome());
    assert_eq!(app.message_area, layout.transcript);
    app.state.busy = true;
    queue(&mut app, &tx, &"很长的消息".repeat(20));
    app.queue.expanded = true;
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let y = app.message_area.bottom() + 1;
    for x in 15..18 {
        assert_eq!(buffer[(x, y)].symbol(), ".");
        assert_eq!(buffer[(x, y)].fg, Color::Cyan);
    }
}

#[test]
fn expanded_queue_shows_all_of_up_to_four_messages_and_tiny_terminals_are_safe() {
    let (tx, _rx) = mpsc::channel(8);
    for count in 1..=4 {
        let mut app = app();
        app.state.busy = true;
        for index in 1..=count {
            queue(
                &mut app,
                &tx,
                &format!("消息 {index} {}", "很长的消息".repeat(20)),
            );
        }
        app.queue.expanded = true;
        for width in [1, 4, 20, 80] {
            for height in [1, 4, 8, 24] {
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal
                    .draw(|frame| render::render(frame, &mut app))
                    .unwrap();
            }
        }
        assert_eq!(app.queue.height(), 1 + count as u16);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let y = app.message_area.bottom() + 1;
        for index in 0..count {
            assert_eq!(
                buffer[(6, y + index as u16)].symbol(),
                (index + 1).to_string()
            );
            assert_eq!(buffer[(7, y + index as u16)].symbol(), ".");
            for x in 2..6 {
                assert_eq!(buffer[(x, y + index as u16)].symbol(), " ");
            }
        }
    }
}
