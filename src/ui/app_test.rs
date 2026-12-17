use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use tokio::sync::mpsc;

use super::{Action, App, Command, Screen, Update};
use crate::protocol::AgentState;

fn state() -> AgentState {
    AgentState {
        items_revision: 0,
        items_patch_from: None,
        session_id: "test".into(),
        session_title: "New session".into(),
        cwd: "/project".into(),
        restored_input: None,
        restored_images: vec![],
        revision: 0,
        busy: false,
        items: vec![],
        model_name: "Model".into(),
        thinking_level: "off".into(),
        thinking_label: "off".into(),
        context_window: 272_000,
        context_tokens: Some(0),
        cache_hit_rate: None,
        error: None,
        permission_request: None,
        full_access: false,
        mcp_servers: vec![],
        prompts: vec![],
        skills: vec![],
    }
}
#[test]
fn worktree_drafts_restore_after_failure_restart_and_fast_acknowledgement() {
    let input = "/worktree title task\nsecond line";
    let mut initial = state();
    initial.restored_input = Some(input.into());
    let mut app = App::new(initial.clone());
    assert_eq!(app.editor.lines().join("\n"), input);
    // An unchanged poll must not overwrite edits to the restored draft.
    app.editor.insert_str(" edited");
    let edited = app.editor.lines().join("\n");
    app.update(Update::State(initial.clone()));
    assert_eq!(app.editor.lines().join("\n"), edited);
    // Even if creation failed before its acknowledgement, the original draft survives.
    app.update(Update::Applied(Action::Prompt, initial));
    assert_eq!(app.editor.lines().join("\n"), input);
    let mut running = state();
    running.busy = true;
    app.update(Update::Applied(Action::Prompt, running));
    assert!(app.editor.lines().join("\n").is_empty());
    let mut failed = state();
    failed.restored_input = Some(input.into());
    app.update(Update::State(failed));
    assert_eq!(app.editor.lines().join("\n"), input);
}

#[test]
fn resuming_the_current_session_restores_worktree_input_without_overwriting_poll_edits() {
    let input = "/worktree title task\nsecond line";
    let mut restored = state();
    restored.restored_input = Some(input.into());
    let mut app = App::new(restored.clone());
    app.editor.insert_str(" edited");

    app.update(Update::Applied(Action::Session, restored.clone()));
    assert_eq!(app.editor.lines().join("\n"), input);

    app.editor.insert_str(" edited again");
    let edited = app.editor.lines().join("\n");
    app.update(Update::State(restored.clone()));
    assert_eq!(app.editor.lines().join("\n"), edited);

    app.update(Update::Applied(Action::Session, restored));
    assert_eq!(app.editor.lines().join("\n"), input);
    app.update(Update::Applied(Action::Session, state()));
    assert!(app.editor.lines().join("\n").is_empty());
}

#[test]
fn worktree_creation_keeps_cancel_and_exit_but_disables_hidden_controls() {
    use crate::protocol::{ConversationItem, ItemKind};
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    app.state.busy = true;
    app.state.items.push(ConversationItem {
        kind: ItemKind::Notice,
        text: "Creating worktree".into(),
        images: vec![],
        status: Some("creatingWorktree".into()),
        started_at: Some(100),
        finished_at: None,
        tool_name: None,
        command: None,
        output: None,
    });
    app.editor.insert_str("/");
    app.handle(
        Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        &tx,
    );
    settle(&mut app, &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::Cancel));
    app.screen = Screen::Sessions {
        entries: vec![],
        selected: 0,
        loading: false,
        scroll: 0,
        rows: 0,
    };
    app.handle(
        Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        &tx,
    );
    settle(&mut app, &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::Cancel));
    app.screen = Screen::Conversation;
    for (code, modifiers) in [
        (KeyCode::Char('x'), KeyModifiers::NONE),
        (KeyCode::Enter, KeyModifiers::NONE),
        (KeyCode::Char('r'), KeyModifiers::CONTROL),
        (KeyCode::Char('`'), KeyModifiers::CONTROL),
        (KeyCode::Char('p'), KeyModifiers::CONTROL),
        (KeyCode::BackTab, KeyModifiers::SHIFT),
    ] {
        assert!(!app.handle(Event::Key(KeyEvent::new(code, modifiers)), &tx));
    }
    app.handle(Event::Paste("hidden paste".into()), &tx);
    app.message_area = ratatui::layout::Rect::new(0, 0, 80, 20);
    app.handle(
        Event::Mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::ScrollUp,
            column: 5,
            row: 5,
            modifiers: KeyModifiers::NONE,
        }),
        &tx,
    );
    assert!(rx.try_recv().is_err());
    assert_eq!(app.editor.lines(), &["/"]);
    assert!(matches!(app.screen, Screen::Conversation));
    assert_eq!(app.scroll_from_bottom, 0);
    assert!(!app.handle(key(KeyCode::Char('d'), KeyModifiers::CONTROL), &tx));
    assert!(app.handle(key(KeyCode::Char('d'), KeyModifiers::CONTROL), &tx));
}

#[test]
fn failed_worktree_creation_is_not_announced_as_completion() {
    use crate::protocol::{ConversationItem, ItemKind};
    let mut app = App::new(state());
    app.state.busy = true;
    let mut failed = state();
    failed.items.push(ConversationItem {
        kind: ItemKind::Notice,
        text: "Worktree creation failed".into(),
        images: vec![],
        status: Some("worktreeError".into()),
        started_at: Some(100),
        finished_at: Some(200),
        tool_name: None,
        command: None,
        output: Some("Branch model must return 2–3 English words".into()),
    });
    app.update(Update::State(failed));
    assert!(!app.state.busy);
    assert_eq!(
        app.notifications,
        [super::terminal_integration::Notification::error(
            "Branch model must return 2–3 English words",
        )]
    );
    assert!(app.diagnostics.is_empty());
}

#[test]
fn shortcuts_route_to_core_and_overlays_keep_the_draft() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    app.editor.insert_str("draft");
    app.state.busy = true;
    app.handle(key(KeyCode::Char('p'), KeyModifiers::CONTROL), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::CycleModel));
    app.handle(key(KeyCode::BackTab, KeyModifiers::SHIFT), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::CycleThinking));
    app.handle(key(KeyCode::Char('r'), KeyModifiers::CONTROL), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::ListSessions));
    assert!(matches!(app.screen, Screen::Sessions { .. }));
    app.handle(key(KeyCode::Esc, KeyModifiers::NONE), &tx);
    assert_eq!(app.editor.lines().join("\n"), "draft");
}
#[test]
fn session_picker_selects_resumes_and_does_not_resume_while_busy() {
    use crate::protocol::SessionSummary;
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    app.handle(key(KeyCode::Char('r'), KeyModifiers::CONTROL), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::ListSessions));
    let entries = vec![
        SessionSummary {
            id: "test".into(),
            title: "First".into(),
            updated_at: 1.0,
        },
        SessionSummary {
            id: "second".into(),
            title: "Second".into(),
            updated_at: 2.0,
        },
    ];
    app.update(Update::Sessions(entries.clone()));
    app.handle(key(KeyCode::Down, KeyModifiers::NONE), &tx);
    app.state.busy = true;
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    assert!(rx.try_recv().is_err());
    assert!(matches!(app.screen, Screen::Conversation));
    app.state.busy = false;
    app.handle(key(KeyCode::Char('r'), KeyModifiers::CONTROL), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::ListSessions));
    app.update(Update::Sessions(entries));
    app.handle(key(KeyCode::Down, KeyModifiers::NONE), &tx);
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::ResumeSession(id) if id == "second"));
    app.update(Update::Applied(Action::Session, state()));
    assert!(matches!(app.screen, Screen::Conversation));
}
#[test]
fn background_title_updates_preserve_session_picker_selection_and_editor_draft() {
    use crate::protocol::SessionSummary;
    let mut app = App::new(state());
    app.editor.insert_str("keep my draft");
    let entry = |id: &str, title: &str| SessionSummary {
        id: id.into(),
        title: title.into(),
        updated_at: 1.0,
    };
    app.screen = Screen::Sessions {
        entries: vec![entry("test", "first"), entry("second", "fallback")],
        selected: 1,
        loading: false,
        scroll: 0,
        rows: 0,
    };
    app.update(Update::Sessions(vec![
        entry("second", "generated title"),
        entry("test", "first"),
    ]));
    assert!(
        matches!(&app.screen, Screen::Sessions { entries, selected: 0, loading: false, .. }
        if entries[0].id == "second" && entries[0].title == "generated title")
    );
    assert_eq!(app.editor.lines().join("\n"), "keep my draft");
}

#[test]
fn mouse_wheel_scrolls_only_the_message_viewport_and_can_return_to_tail() {
    use crossterm::event::{MouseEvent, MouseEventKind};
    use ratatui::layout::Rect;
    let (tx, _) = mpsc::channel(8);
    let mut app = App::new(state());
    app.message_area = Rect::new(1, 1, 78, 17);
    let step = super::mouse::wheel_lines() as usize;
    let wheel = |kind, row| {
        Event::Mouse(MouseEvent {
            kind,
            column: 4,
            row,
            modifiers: KeyModifiers::NONE,
        })
    };
    app.handle(wheel(MouseEventKind::ScrollUp, 4), &tx);
    assert_eq!(app.scroll_from_bottom, step);
    app.handle(wheel(MouseEventKind::ScrollUp, 20), &tx);
    assert_eq!(app.scroll_from_bottom, step);
    app.handle(wheel(MouseEventKind::ScrollDown, 4), &tx);
    assert_eq!(app.scroll_from_bottom, 0);
}
#[test]
fn wheel_event_bursts_are_not_multiplied_and_reversals_are_not_dropped() {
    use crossterm::event::{MouseEvent, MouseEventKind};
    let (tx, _rx) = mpsc::channel(8);
    let mut app = App::new(state());
    app.message_area = ratatui::layout::Rect::new(0, 0, 80, 20);
    let wheel = |kind| {
        Event::Mouse(MouseEvent {
            kind,
            column: 3,
            row: 4,
            modifiers: KeyModifiers::NONE,
        })
    };
    let step = super::mouse::wheel_lines() as usize;
    for _ in 0..6 {
        app.handle(wheel(MouseEventKind::ScrollUp), &tx);
    }
    assert_eq!(app.scroll_from_bottom, 6 * step);
    for _ in 0..3 {
        app.handle(wheel(MouseEventKind::ScrollDown), &tx);
    }
    assert_eq!(app.scroll_from_bottom, 3 * step);
    app.handle(wheel(MouseEventKind::ScrollUp), &tx);
    app.handle(wheel(MouseEventKind::ScrollDown), &tx);
    assert_eq!(app.scroll_from_bottom, 3 * step);
    for _ in 0..20 {
        app.handle(wheel(MouseEventKind::ScrollDown), &tx);
    }
    assert_eq!(app.scroll_from_bottom, 0);
}

#[test]
fn removed_slash_commands_are_sent_as_normal_text() {
    // Only input no built-in command starts with stays a message: removed
    // commands, wrong casing and names that merely share a prefix.
    for text in ["/quit", "/quit now", "/Compact", "/Help", "/helper"] {
        let (tx, mut rx) = mpsc::channel(8);
        let mut app = App::new(state());
        app.editor.insert_str(text);
        assert!(!app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx));
        assert!(matches!(rx.try_recv().unwrap(), Command::Prompt(value) if value == text));
    }
}

fn key(code: KeyCode, modifiers: KeyModifiers) -> Event {
    Event::Key(KeyEvent::new(code, modifiers))
}

/// Settle the double-tap window so a lone Esc press runs its deferred abort.
fn settle(app: &mut App, tx: &mpsc::Sender<Command>) {
    app.tick(std::time::Instant::now() + super::rewind::TAP_WINDOW, tx);
}

#[test]
fn the_redraw_tick_rotates_a_working_status_that_outlived_its_maximum() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = App::new(state());
    // Idle, the hidden status keeps its verb however stale its window is.
    app.working.begin(1_000);
    let label = app.working.label(0);
    app.tick(std::time::Instant::now(), &tx);
    assert_eq!(app.working.label(0), label);
    // A running turn that outlives the maximum takes a new verb on the tick.
    app.state.busy = true;
    app.tick(std::time::Instant::now(), &tx);
    assert_ne!(app.working.label(0), label);
}

#[test]
fn multiline_paste_never_submits_until_a_separate_enter() {
    for pasted in [
        "first\r\n第二行😀\rthird\n",
        "\nfirst\nsecond\n",
        "literal\r\n/new\r\n/cancel\r\nlast\r\n",
    ] {
        let (tx, mut rx) = mpsc::channel(8);
        let mut app = App::new(state());
        let expected = super::paste::normalize_newlines(pasted);
        app.handle(Event::Paste(pasted.into()), &tx);
        assert!(
            rx.try_recv().is_err(),
            "Paste must not execute input: {pasted:?}"
        );
        assert_eq!(app.editor.lines().join("\n"), expected);
        app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
        assert!(matches!(rx.try_recv().unwrap(), Command::Prompt(text) if text == expected));
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn submits_once_preserves_failed_drafts_and_clears_acknowledged_input() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    app.handle(Event::Paste("hello\nworld".into()), &tx);
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    assert!(app.busy());
    assert!(matches!(rx.try_recv().unwrap(), Command::Prompt(text) if text == "hello\nworld"));
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    assert!(rx.try_recv().is_err());
    app.update(Update::Error(
        Some(Action::Prompt),
        "network unavailable".into(),
    ));
    assert_eq!(app.editor.lines().join("\n"), "hello\nworld");
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    app.update(Update::State(state()));
    assert!(app.pending_prompt);
    assert_eq!(app.editor.lines().join("\n"), "");
    app.update(Update::Applied(Action::Prompt, state()));
    assert_eq!(app.editor.lines().join("\n"), "");
}
#[test]
fn compact_is_submitted_once_without_a_prompt_and_preserves_rejected_input() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    app.editor.insert_str("  /compact  ");
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::Compact));
    assert!(app.pending_prompt);
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    assert!(rx.try_recv().is_err());
    app.update(Update::State(state()));
    assert_eq!(app.editor.lines().join("\n"), "  /compact  ");
    app.update(Update::Error(
        Some(Action::Compact),
        "No conversation to compact".into(),
    ));
    assert!(!app.pending_prompt);
    assert_eq!(app.editor.lines().join("\n"), "  /compact  ");
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::Compact));
    let mut accepted = state();
    accepted.busy = true;
    app.update(Update::Applied(Action::Compact, accepted));
    assert!(!app.pending_prompt);
    assert_eq!(app.editor.lines().join("\n"), "");
    assert!(app.state.busy);
    app.editor.insert_str("/compact");
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    assert!(rx.try_recv().is_err());
    assert_eq!(app.editor.lines().join("\n"), "/compact");
    app.handle(key(KeyCode::Esc, KeyModifiers::NONE), &tx);
    settle(&mut app, &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::Cancel));
}

#[test]
fn reload_routes_without_submitting_a_prompt_or_resetting_the_view_and_preserves_failed_drafts() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    app.scroll_from_bottom = 17;
    app.editor.insert_str(" /reload ");
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::Reload));
    assert!(app.pending_reload);
    assert!(!app.pending_prompt);
    app.handle(Event::Paste("blocked".into()), &tx);
    assert_eq!(app.editor.lines().join("\n"), " /reload ");
    assert_eq!(app.scroll_from_bottom, 17);
    app.update(Update::Error(
        Some(Action::Reload),
        "invalid configuration".into(),
    ));
    assert!(!app.pending_reload);
    assert_eq!(app.editor.lines().join("\n"), " /reload ");
    app.scroll_from_bottom = 17;
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::Reload));
    app.update(Update::Applied(Action::Reload, state()));
    assert!(!app.pending_reload);
    assert_eq!(app.editor.lines().join("\n"), "");
    assert_eq!(app.scroll_from_bottom, 17);
    assert_eq!(
        app.notifications.len(),
        1,
        "only the earlier configuration error, no completion notification"
    );
    app.editor.insert_str("/reload");
    app.state.busy = true;
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    assert!(rx.try_recv().is_err());
    assert_eq!(app.editor.lines().join("\n"), "/reload");
}

#[test]
fn removed_shortcuts_do_not_open_overlays_create_sessions_or_edit_the_draft() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    app.editor.insert_str("original draft");
    for busy in [false, true] {
        app.state.busy = busy;
        for letter in ['h', 'n'] {
            app.handle(key(KeyCode::Char(letter), KeyModifiers::CONTROL), &tx);
            assert!(rx.try_recv().is_err());
            assert!(matches!(app.screen, Screen::Conversation));
            assert_eq!(app.editor.lines().join("\n"), "original draft");
            assert!(!app.input_pending());
            assert!(app.diagnostics.is_empty());
        }
    }
}

#[test]
fn session_replacement_blocks_edits_until_acknowledged_and_preserves_failed_drafts() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    app.editor.insert_str("/new");
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::NewSession));
    for event in [
        Event::Paste("new text".into()),
        key(KeyCode::Char('x'), KeyModifiers::NONE),
        key(KeyCode::Enter, KeyModifiers::ALT),
        key(KeyCode::Char('j'), KeyModifiers::CONTROL),
        key(KeyCode::Char('c'), KeyModifiers::CONTROL),
        key(KeyCode::Up, KeyModifiers::NONE),
        key(KeyCode::Down, KeyModifiers::NONE),
    ] {
        app.handle(event, &tx);
    }
    assert_eq!(app.editor.lines().join("\n"), "/new");
    assert!(app.clipboard.is_none());
    app.update(Update::Error(
        Some(Action::Session),
        "cannot replace".into(),
    ));
    app.handle(Event::Paste(" kept".into()), &tx);
    assert_eq!(app.editor.lines().join("\n"), "/new kept");
}

#[test]
fn clipboard_paste_inserts_paths_and_text_without_submitting_or_losing_failed_drafts() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    app.editor.insert_str("read ");
    app.handle(key(KeyCode::Char('v'), KeyModifiers::CONTROL), &tx);
    assert!(app.clipboard_paste_pending);
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    assert!(rx.try_recv().is_err());
    let path = format!("/tmp/image-{}.png", "a".repeat(64));
    app.finish_clipboard_paste(Ok(super::paste::Paste::Text(path.clone())));
    assert!(!app.clipboard_paste_pending);
    assert_eq!(app.editor.lines().join("\n"), format!("read {path}"));
    app.handle(key(KeyCode::Char('v'), KeyModifiers::CONTROL), &tx);
    app.finish_clipboard_paste(Err(anyhow::anyhow!("clipboard unavailable")));
    assert_eq!(app.editor.lines().join("\n"), format!("read {path}"));
    assert!(
        app.diagnostics
            .last()
            .unwrap()
            .item
            .text
            .contains("clipboard unavailable")
    );
    app.handle(key(KeyCode::Char('v'), KeyModifiers::CONTROL), &tx);
    app.finish_clipboard_paste(Ok(super::paste::Paste::Text("\r\nnext line".into())));
    assert_eq!(
        app.editor.lines().join("\n"),
        format!("read {path}\nnext line")
    );
    assert!(rx.try_recv().is_err());
}

fn long_text(lines: usize) -> String {
    (0..lines)
        .map(|line| format!("line {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn long_pastes_collapse_in_the_editor_and_expand_when_submitted() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    let text = long_text(12);
    app.handle(Event::Paste(text.clone()), &tx);
    assert_eq!(app.editor.lines().join("\n"), "[paste #1 +12 lines]");
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::Prompt(prompt) if prompt == text));
    assert_eq!(app.editor.lines().join("\n"), "");
    // A rejected prompt restores its marker and expands again on the next submission.
    app.update(Update::Error(
        Some(Action::Prompt),
        "network unavailable".into(),
    ));
    assert_eq!(app.editor.lines().join("\n"), "[paste #1 +12 lines]");
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::Prompt(prompt) if prompt == text));
    app.update(Update::Applied(Action::Prompt, state()));
    assert_eq!(app.editor.lines().join("\n"), "");
    app.handle(Event::Paste(text), &tx);
    assert_eq!(app.editor.lines().join("\n"), "[paste #2 +12 lines]");
}

#[test]
fn terminal_pastes_keep_windows_terminal_carriage_return_line_breaks() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    // Windows Terminal rewrites every pasted line break as a bare carriage
    // return, whether the clipboard held \n, \r\n, or \r.
    app.handle(Event::Paste("first\rsecond\rthird".into()), &tx);
    assert_eq!(app.editor.lines(), &["first", "second", "third"]);
    let text = (0..12)
        .map(|line| format!("line {line}"))
        .collect::<Vec<_>>()
        .join("\r");
    app.handle(Event::Paste(text.clone()), &tx);
    // The marker counts the pasted lines and keeps the hidden text intact.
    assert_eq!(
        app.editor.lines().join("\n"),
        "first\nsecond\nthird[paste #1 +12 lines]"
    );
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    let expected = format!("first\nsecond\nthird{}", text.replace('\r', "\n"));
    assert!(matches!(rx.try_recv().unwrap(), Command::Prompt(prompt) if prompt == expected));
}

#[test]
fn clipboard_text_paste_collapses_and_copying_expands_the_marker() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    let text = long_text(12);
    app.editor.insert_str("read ");
    app.request_clipboard_paste();
    app.finish_clipboard_paste(Ok(super::paste::Paste::Text(text.clone())));
    assert_eq!(app.editor.lines().join("\n"), "read [paste #1 +12 lines]");
    app.handle(key(KeyCode::Char('c'), KeyModifiers::CONTROL), &tx);
    assert_eq!(app.clipboard, Some(format!("read {text}")));
    assert!(rx.try_recv().is_err());
}

#[test]
fn restored_long_drafts_collapse_and_resubmit_the_original_text() {
    let text = long_text(12);
    let mut restored = state();
    restored.restored_input = Some(text.clone());
    let mut app = App::new(restored.clone());
    assert_eq!(app.editor.lines().join("\n"), "[paste #1 +12 lines]");
    // An unchanged poll must neither re-collapse nor overwrite edits to the restored draft.
    app.editor.insert_str(" tail");
    app.update(Update::State(restored.clone()));
    assert_eq!(app.editor.lines().join("\n"), "[paste #1 +12 lines] tail");
    let (tx, mut rx) = mpsc::channel(8);
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    assert!(
        matches!(rx.try_recv().unwrap(), Command::Prompt(prompt) if prompt == format!("{text} tail"))
    );
    // Resuming restores the same draft under a fresh marker.
    app.update(Update::Applied(Action::Session, restored));
    assert_eq!(app.editor.lines().join("\n"), "[paste #2 +12 lines]");
}

#[test]
fn literal_paste_markers_are_preserved_in_copy_submission_and_new_sessions() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    let marker = "[paste #1 +12 lines]";
    let hidden = long_text(12);
    app.handle(Event::Paste(format!("quote {marker}: ")), &tx);
    app.handle(Event::Paste(hidden.clone()), &tx);
    app.handle(Event::Paste(format!("; literal {marker}")), &tx);
    let expected = format!("quote {marker}: {hidden}; literal {marker}");
    app.handle(key(KeyCode::Char('c'), KeyModifiers::CONTROL), &tx);
    assert_eq!(app.clipboard.as_deref(), Some(expected.as_str()));
    // A failed copy preserves the position metadata and the original draft.
    app.finish_clipboard_copy(Err(std::io::Error::other("clipboard unavailable")));
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::Prompt(prompt) if prompt == expected));
    app.update(Update::Applied(Action::Prompt, state()));
    app.handle(Event::Paste(marker.into()), &tx);
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::Prompt(prompt) if prompt == marker));
    app.update(Update::Applied(Action::Prompt, state()));
    let mut next = state();
    next.session_id = "another-session".into();
    app.update(Update::Applied(Action::Session, next));
    app.handle(Event::Paste(marker.into()), &tx);
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::Prompt(prompt) if prompt == marker));
}

#[test]
fn keyboard_undo_restores_paste_metadata_before_copying() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = App::new(state());
    let hidden = long_text(12);
    app.handle(Event::Paste(hidden.clone()), &tx);
    app.handle(key(KeyCode::Char('u'), KeyModifiers::CONTROL), &tx);
    assert_eq!(app.editor.lines().join("\n"), "");
    assert!(app.editor.redo());
    app.handle(key(KeyCode::Char('c'), KeyModifiers::CONTROL), &tx);
    assert_eq!(app.clipboard.as_deref(), Some(hidden.as_str()));
    app.finish_clipboard_copy(Ok(()));
    assert_eq!(app.editor.lines().join("\n"), "");
    assert!(!app.editor.undo());
}

#[test]
fn clipboard_paste_is_ignored_on_overlays_and_while_waiting_for_acknowledgement() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = App::new(state());
    app.screen = Screen::Sessions {
        entries: vec![],
        selected: 0,
        loading: false,
        scroll: 0,
        rows: 0,
    };
    app.handle(key(KeyCode::Char('v'), KeyModifiers::CONTROL), &tx);
    assert!(!app.clipboard_paste_pending);
    app.screen = Screen::Conversation;
    app.pending_prompt = true;
    app.handle(key(KeyCode::Char('v'), KeyModifiers::CONTROL), &tx);
    assert!(!app.clipboard_paste_pending);
    app.pending_prompt = false;
    app.state.busy = true;
    app.handle(key(KeyCode::Char('v'), KeyModifiers::CONTROL), &tx);
    assert!(app.clipboard_paste_pending);
    app.screen = Screen::Sessions {
        entries: vec![],
        selected: 0,
        loading: false,
        scroll: 0,
        rows: 0,
    };
    app.finish_clipboard_paste(Ok(super::paste::Paste::Text("ignored".into())));
    assert_eq!(app.editor.lines().join("\n"), "");
    assert!(!app.clipboard_paste_pending);
}

#[test]
fn connection_recovery_keeps_diagnostics_and_drafts_without_duplicating_errors() {
    let mut app = App::new(state());
    app.editor.insert_str("draft");
    app.update(Update::Error(None, "connection unavailable".into()));
    app.update(Update::Error(None, "connection unavailable".into()));
    assert_eq!(app.diagnostics.len(), 1);
    assert_eq!(app.diagnostics[0].item.text, "connection unavailable");
    app.update(Update::State(state()));
    assert_eq!(app.diagnostics.len(), 1);
    app.update(Update::Error(None, "connection unavailable".into()));
    assert_eq!(app.diagnostics.len(), 2);
    app.update(Update::Error(
        Some(Action::Prompt),
        "submission failed".into(),
    ));
    app.update(Update::State(state()));
    assert_eq!(app.diagnostics.len(), 3);
    assert_eq!(app.diagnostics[2].item.text, "submission failed");
    assert_eq!(app.editor.lines().join("\n"), "draft");
}

#[test]
fn handles_newlines_scroll_cancel_and_exit() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    app.handle(key(KeyCode::Char('j'), KeyModifiers::CONTROL), &tx);
    assert_eq!(app.editor.lines().len(), 2);
    app.handle(key(KeyCode::PageUp, KeyModifiers::NONE), &tx);
    assert_eq!(app.scroll_from_bottom, 6);
    app.handle(key(KeyCode::PageUp, KeyModifiers::NONE), &tx);
    assert_eq!(app.scroll_from_bottom, 12);
    app.handle(key(KeyCode::PageDown, KeyModifiers::NONE), &tx);
    assert_eq!(app.scroll_from_bottom, 6);
    app.handle(key(KeyCode::PageDown, KeyModifiers::NONE), &tx);
    app.handle(key(KeyCode::PageDown, KeyModifiers::NONE), &tx);
    assert_eq!(app.scroll_from_bottom, 0);
    app.handle(key(KeyCode::End, KeyModifiers::CONTROL), &tx);
    assert_eq!(app.scroll_from_bottom, 0);
    app.state.busy = true;
    assert!(!app.handle(key(KeyCode::Esc, KeyModifiers::NONE), &tx));
    settle(&mut app, &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::Cancel));
    app.state.busy = false;
    assert!(!app.handle(key(KeyCode::Char('c'), KeyModifiers::CONTROL), &tx));
    assert!(!app.handle(key(KeyCode::Char('d'), KeyModifiers::CONTROL), &tx));
    assert!(app.handle(key(KeyCode::Char('d'), KeyModifiers::CONTROL), &tx));
}

#[test]
fn pasted_image_marker_is_attached_to_prompt_steer_and_restored_after_failure() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    app.editor.insert_str("look ");
    app.handle(key(KeyCode::Char('v'), KeyModifiers::CONTROL), &tx);
    assert!(app.clipboard_paste_pending);
    app.finish_clipboard_paste(Ok(super::paste::Paste::Image(super::paste::PastedImage {
        url: "data:image/png;base64,AA==".into(),
    })));
    assert_eq!(app.editor.lines().join("\n"), "look [image #1]");
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    let command = rx.try_recv().unwrap();
    let super::Command::PromptContent(content) = command else {
        panic!("expected prompt content");
    };
    assert_eq!(content.text, "look [image #1]");
    assert_eq!(
        content.attachments,
        vec![serde_json::json!({
            "type": "image_url",
            "image_url": {"url": "data:image/png;base64,AA=="},
            "sparrow": {"placeholder": "[image #1]"},
        })]
    );
    assert_eq!(
        app.pending_message.as_ref().unwrap().item.text,
        "look [image #1]"
    );

    // A rejected submission restores the marker with its attachment still bound.
    app.update(Update::Error(Some(Action::Prompt), "network".into()));
    assert_eq!(app.editor.lines().join("\n"), "look [image #1]");
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    let super::Command::PromptContent(content) = rx.try_recv().unwrap() else {
        panic!("expected restored prompt content");
    };
    assert_eq!(content.attachments.len(), 1);

    // Alt+Enter steering also carries the image.
    app.update(Update::Error(Some(Action::Prompt), "network".into()));
    app.state.busy = true;
    app.handle(key(KeyCode::Enter, KeyModifiers::ALT), &tx);
    let super::Command::SteerContent(content) = rx.try_recv().unwrap() else {
        panic!("expected steer content");
    };
    assert_eq!(content.text, "look [image #1]");
    assert_eq!(content.attachments.len(), 1);
}

#[test]
fn image_only_prompt_sends_its_marker_and_attachment() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    app.finish_clipboard_paste(Ok(super::paste::Paste::Image(super::paste::PastedImage {
        url: "data:image/png;base64,AA==".into(),
    })));
    assert_eq!(app.editor.lines().join("\n"), "[image #1]");
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    let super::Command::PromptContent(content) = rx.try_recv().unwrap() else {
        panic!("expected prompt content");
    };
    assert_eq!(content.text, "[image #1]");
    assert_eq!(content.attachments.len(), 1);
    assert_eq!(app.editor.lines().join("\n"), "");
}

#[test]
fn history_recall_reloads_images_from_the_cache_and_warns_when_missing() {
    use crate::protocol::{ItemKind, UserImage};
    let directory = tempfile::tempdir().unwrap();
    let bytes = b"GIF89a".to_vec();
    let url = crate::core::images::data_url(&bytes, "image/gif");
    let file = crate::core::images::asset_name(&url).unwrap();
    crate::core::images::write_asset(directory.path(), &url, &bytes).unwrap();
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    app.images_dir = directory.path().to_path_buf();
    app.state.items.push(crate::protocol::ConversationItem {
        kind: ItemKind::User,
        text: "see [image #1]".into(),
        images: vec![UserImage {
            file: file.clone(),
            placeholder: "[image #1]".into(),
        }],
        tool_name: None,
        command: None,
        output: None,
        status: None,
        started_at: None,
        finished_at: None,
    });
    app.handle(key(KeyCode::Up, KeyModifiers::NONE), &tx);
    assert_eq!(app.editor.lines().join("\n"), "see [image #1]");
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    let super::Command::PromptContent(content) = rx.try_recv().unwrap() else {
        panic!("expected recalled prompt content");
    };
    assert_eq!(content.attachments.len(), 1);
    assert_eq!(content.attachments[0]["image_url"]["url"], url);

    // Missing files leave the placeholder in place and raise a notice.
    std::fs::remove_file(directory.path().join(&file)).unwrap();
    let mut app = App::new(state());
    app.images_dir = directory.path().to_path_buf();
    app.state.items.push(crate::protocol::ConversationItem {
        kind: ItemKind::User,
        text: "see [image #1]".into(),
        images: vec![UserImage {
            file,
            placeholder: "[image #1]".into(),
        }],
        tool_name: None,
        command: None,
        output: None,
        status: None,
        started_at: None,
        finished_at: None,
    });
    app.handle(key(KeyCode::Up, KeyModifiers::NONE), &tx);
    assert_eq!(app.editor.lines().join("\n"), "see [image #1]");
    assert_eq!(
        app.notice(std::time::Instant::now()),
        Some("Image file missing")
    );
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::Prompt(text) if text == "see [image #1]"));
}

#[test]
fn restored_input_restores_cached_image_attachments() {
    use crate::protocol::UserImage;
    let directory = tempfile::tempdir().unwrap();
    let bytes = b"GIF89a".to_vec();
    let url = crate::core::images::data_url(&bytes, "image/gif");
    let file = crate::core::images::asset_name(&url).unwrap();
    crate::core::images::write_asset(directory.path(), &url, &bytes).unwrap();
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    app.images_dir = directory.path().to_path_buf();
    let mut restored = state();
    restored.restored_input = Some("/worktree task [image #1]".into());
    restored.restored_images = vec![UserImage {
        file,
        placeholder: "[image #1]".into(),
    }];
    app.update(Update::State(restored));
    assert_eq!(app.editor.lines().join("\n"), "/worktree task [image #1]");
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    let super::Command::PromptContent(content) = rx.try_recv().unwrap() else {
        panic!("expected restored prompt content");
    };
    assert_eq!(content.attachments.len(), 1);
    assert_eq!(content.attachments[0]["image_url"]["url"], url);
}

#[test]
fn startup_restores_cached_image_attachments_on_initial_state() {
    use crate::protocol::UserImage;
    let directory = tempfile::tempdir().unwrap();
    let bytes = b"GIF89a".to_vec();
    let url = crate::core::images::data_url(&bytes, "image/gif");
    let file = crate::core::images::asset_name(&url).unwrap();
    crate::core::images::write_asset(directory.path(), &url, &bytes).unwrap();

    let (tx, mut rx) = mpsc::channel(8);
    let mut initial = state();
    initial.restored_input = Some("/worktree resume [image #1]".into());
    initial.restored_images = vec![UserImage {
        file: file.clone(),
        placeholder: "[image #1]".into(),
    }];
    let mut app = App::with_images_dir(initial, directory.path().to_path_buf());
    assert_eq!(app.editor.lines().join("\n"), "/worktree resume [image #1]");
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    let super::Command::PromptContent(content) = rx.try_recv().unwrap() else {
        panic!("expected restored prompt content");
    };
    assert_eq!(content.attachments.len(), 1);
    assert_eq!(content.attachments[0]["image_url"]["url"], url);

    std::fs::remove_file(directory.path().join(&file)).unwrap();
    let mut missing = state();
    missing.restored_input = Some("/worktree resume [image #1]".into());
    missing.restored_images = vec![UserImage {
        file,
        placeholder: "[image #1]".into(),
    }];
    let mut app = App::with_images_dir(missing, directory.path().to_path_buf());
    assert_eq!(
        app.notice(std::time::Instant::now()),
        Some("Image file missing")
    );
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::Prompt(text) if text == "/worktree resume [image #1]"
    ));
}
