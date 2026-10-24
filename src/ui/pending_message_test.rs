use super::{
    Action, App, Command, Update,
    message::MessageBlock,
    render,
    render_test::{app, rendered_screen},
    theme::Theme,
};
use crate::protocol::{ConversationItem, ItemKind};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use tokio::sync::mpsc;

fn press_key(app: &mut App, tx: &mpsc::Sender<Command>, code: KeyCode, modifiers: KeyModifiers) {
    let _ = app.handle(Event::Key(KeyEvent::new(code, modifiers)), tx);
}

fn user_item(text: &str) -> ConversationItem {
    ConversationItem {
        kind: ItemKind::User,
        text: text.into(),
        file_preview: None,
        status: None,
        tool_name: None,
        command: None,
        output: None,
        started_at: None,
        finished_at: None,
    }
}

#[test]
fn prompt_submission_shows_optimistic_pending_message_and_clears_editor_immediately() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.editor.insert_str("Hello optimistic world");

    // Press Enter to submit prompt
    press_key(&mut app, &tx, KeyCode::Enter, KeyModifiers::NONE);

    // Command sent through channel
    assert!(matches!(rx.try_recv(), Ok(Command::Prompt(t)) if t == "Hello optimistic world"));

    // Optimistic pending_message is created
    assert!(app.pending_message.is_some());
    let pending = app.pending_message.as_ref().unwrap();
    assert_eq!(pending.item.kind, ItemKind::User);
    assert_eq!(pending.item.text, "Hello optimistic world");
    assert_eq!(pending.item.status.as_deref(), Some("pending"));

    // Authoritative state items remain unchanged
    assert!(app.state.items.is_empty());
    // The draft is held off-screen while awaiting confirmation.
    assert_eq!(app.editor.lines(), &[""]);

    // Only the optimistic transcript message is visible.
    let screen = rendered_screen(&mut app);
    let matches = screen
        .lines()
        .filter(|line| line.contains("Hello optimistic world"))
        .count();
    assert_eq!(matches, 1);

    // Confirmation clears pending without bringing the submitted draft back.
    let mut confirmed_state = app.state.clone();
    confirmed_state
        .items
        .push(user_item("Hello optimistic world"));
    app.update(Update::Applied(Action::Prompt, confirmed_state));

    assert!(app.pending_message.is_none());
    assert_eq!(app.editor.lines(), &[""]);
    assert_eq!(
        rendered_screen(&mut app)
            .matches("Hello optimistic world")
            .count(),
        1
    );
}

#[test]
fn alt_enter_steer_displays_pending_message() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    app.editor.insert_str("Steering instruction");

    press_key(&mut app, &tx, KeyCode::Enter, KeyModifiers::ALT);

    assert!(matches!(rx.try_recv(), Ok(Command::Steer(t)) if t == "Steering instruction"));
    assert!(app.pending_message.is_some());
    let pending = app.pending_message.as_ref().unwrap();
    assert_eq!(pending.item.text, "Steering instruction");
    assert_eq!(pending.item.status.as_deref(), Some("pending"));
    assert_eq!(app.editor.lines(), &[""]);
    assert_eq!(
        rendered_screen(&mut app)
            .matches("Steering instruction")
            .count(),
        1
    );

    app.update(Update::Error(Some(Action::Prompt), "Steer failed".into()));
    assert!(app.pending_message.is_none());
    assert_eq!(app.editor.lines(), &["Steering instruction"]);
}

#[test]
fn state_update_with_appended_user_clears_pending_even_before_applied_ack() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    app.editor.insert_str("Template prompt: /review");

    press_key(&mut app, &tx, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.pending_message.is_some());

    // Unchanged State must preserve pending_message
    let mut unchanged_state = app.state.clone();
    unchanged_state.revision += 1;
    app.update(Update::State(unchanged_state));
    assert!(
        app.pending_message.is_some(),
        "Unchanged user count must preserve pending message"
    );

    // State update with expanded template text (new user turn) removes pending
    let mut new_state = app.state.clone();
    new_state.items.push(user_item("Expanded template content"));
    app.update(Update::State(new_state));
    assert!(
        app.pending_message.is_none(),
        "Newly appended user item must clear pending message even before Applied"
    );
    assert!(
        app.pending_prompt,
        "Only the explicit acknowledgement clears submission state"
    );
    let screen = rendered_screen(&mut app);
    assert_eq!(screen.matches("Expanded template content").count(), 1);
    assert_eq!(screen.matches("Template prompt: /review").count(), 0);
    assert_eq!(app.editor.lines(), &[""]);
}

#[test]
fn identical_consecutive_user_prompts_clear_pending_by_count() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    app.state.items.push(user_item("repeat text"));

    app.editor.insert_str("repeat text");
    press_key(&mut app, &tx, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.pending_message.is_some());

    // State with same user turn count preserves pending
    let mut state_same = app.state.clone();
    state_same.revision += 1;
    app.update(Update::State(state_same));
    assert!(app.pending_message.is_some());

    // State with incremented user count (consecutive identical text) clears pending
    let mut state_next = app.state.clone();
    state_next.items.push(user_item("repeat text"));
    app.update(Update::State(state_next));
    assert!(
        app.pending_message.is_none(),
        "Incremented user turn count must clear pending message"
    );
}

#[test]
fn failed_prompt_removes_pending_and_restores_editor() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    app.editor.insert_str("Draft to fail");

    press_key(&mut app, &tx, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.pending_message.is_some());
    assert_eq!(app.editor.lines(), &[""]);

    // Core reports operation failure
    app.update(Update::Error(
        Some(Action::Prompt),
        "Failed to send to LLM".into(),
    ));

    assert!(app.pending_message.is_none());
    assert_eq!(
        app.editor.lines(),
        &["Draft to fail"],
        "Editor draft must be restored on error"
    );
    assert_eq!(
        rendered_screen(&mut app).matches("Draft to fail").count(),
        1
    );
}

#[test]
fn failed_prompt_restores_draft_even_after_state_removes_pending_message() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    app.editor.insert_str("Original template prompt");
    press_key(&mut app, &tx, KeyCode::Enter, KeyModifiers::NONE);

    let mut state = app.state.clone();
    state.items.push(user_item("Expanded template prompt"));
    app.update(Update::State(state));
    assert!(app.pending_message.is_none());
    assert_eq!(app.editor.lines(), &[""]);

    app.update(Update::Error(Some(Action::Prompt), "Send failed".into()));
    assert_eq!(app.editor.lines(), &["Original template prompt"]);
}

#[test]
fn queued_prompt_displays_pending_and_restores_queue_on_failure() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;

    // Enqueue message while busy
    app.editor.insert_str("Queued task message");
    press_key(&mut app, &tx, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.queue.messages.len(), 1);
    assert!(app.pending_message.is_none());

    // When draining or sending queued prompt:
    app.state.busy = false;
    app.editor.insert_str("Unsubmitted draft");
    app.drain_queue(&tx);
    assert_eq!(app.editor.lines(), &["Unsubmitted draft"]);

    assert!(matches!(
        rx.try_recv(),
        Ok(Command::QueuedPrompt { text, .. }) if text == "Queued task message"
    ));
    assert!(app.pending_message.is_some());
    let pending = app.pending_message.as_ref().unwrap();
    assert_eq!(pending.item.text, "Queued task message");
    assert_eq!(app.queue.messages.len(), 0);

    // Failed queued prompt removes pending and restores queue
    app.update(Update::Error(
        Some(Action::QueuedPrompt),
        "Queue dispatch error".into(),
    ));
    assert!(app.pending_message.is_none());
    assert_eq!(app.queue.messages.len(), 1);
    assert_eq!(app.queue.messages[0].expanded_text(), "Queued task message");
    assert_eq!(app.editor.lines(), &["Unsubmitted draft"]);
}

#[test]
fn compact_and_reload_do_not_display_pending_message() {
    for text in ["/compact", "/reload"] {
        let (tx, mut rx) = mpsc::channel(8);
        let mut app = app();
        app.editor.insert_str(text);
        press_key(&mut app, &tx, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.pending_message.is_none());
        assert!(matches!(
            (text, rx.try_recv().unwrap()),
            ("/compact", Command::Compact) | ("/reload", Command::Reload)
        ));
    }
}

#[test]
fn full_channel_rejection_does_not_set_pending_and_preserves_editor() {
    let (tx, _rx) = mpsc::channel(1);
    // Fill the channel buffer
    tx.try_send(Command::Cancel).unwrap();

    let mut app = app();
    app.editor.insert_str("Should be rejected");

    press_key(&mut app, &tx, KeyCode::Enter, KeyModifiers::NONE);

    assert!(
        app.pending_message.is_none(),
        "Pending message must not be set when send fails"
    );
    assert_eq!(app.editor.lines(), &["Should be rejected"]);
}

#[test]
fn pending_message_theme_style_uses_muted_foreground() {
    let pending_item = ConversationItem {
        kind: ItemKind::User,
        text: "pending test".into(),
        file_preview: None,
        status: Some("pending".into()),
        tool_name: None,
        command: None,
        output: None,
        started_at: None,
        finished_at: None,
    };
    let normal_user_item = user_item("pending test");

    let pending_block = MessageBlock::new(&pending_item, 80, false, 0);
    let normal_block = MessageBlock::new(&normal_user_item, 80, false, 0);

    let mut expected_style = normal_block.style();
    expected_style.fg = Theme::muted().fg;
    assert_eq!(pending_block.style(), expected_style);
    // No OSC palette is installed in this backend: muted recipes keep the
    // terminal foreground rather than guessing dark-theme RGB values.
    assert_eq!(pending_block.style().fg, Some(ratatui::style::Color::Reset));
    assert_eq!(pending_block.height(), normal_block.height());
    assert_eq!(pending_block.body.lines, normal_block.body.lines);

    // Also verify rendered terminal cells have muted foreground
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    app.editor.insert_str("pending test");
    press_key(&mut app, &tx, KeyCode::Enter, KeyModifiers::NONE);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();

    let screen = super::render_test::screen(&terminal);
    let (y, line) = screen
        .lines()
        .enumerate()
        .find(|(y, line)| {
            (usize::from(app.message_area.y)..usize::from(app.message_area.bottom())).contains(y)
                && line.contains("pending test")
        })
        .expect("Pending message must be visible in the transcript, not just the editor");
    let x = line.find("pending test").unwrap();
    let cell = &terminal.backend().buffer()[(x as u16, y as u16)];
    assert_eq!(Some(cell.fg), Theme::muted().fg);
    assert_eq!(Some(cell.bg), Theme::user().bg);
}

#[test]
fn changing_sessions_drops_the_local_pending_message() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    app.editor.insert_str("Previous session prompt");
    press_key(&mut app, &tx, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.pending_message.is_some());

    let mut state = app.state.clone();
    state.session_id = "other-session".into();
    app.update(Update::Applied(Action::Session, state));
    assert!(app.pending_message.is_none());
    assert!(!rendered_screen(&mut app).contains("Previous session prompt"));
}
