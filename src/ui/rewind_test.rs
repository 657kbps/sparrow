use super::{Action, App, Command, Update, rewind::TAP_WINDOW};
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
    let mut app = super::render_test::app();
    app.state.items = (0..12)
        .map(|index| item("user", &format!("message{index:02}")))
        .collect();
    assert!(super::rewind::open(&mut app));
    let shown = draw_menu(&mut app, 30);
    assert_eq!(super::rewind::popup(&app).height, 11);
    assert_eq!(shown.len(), 10);
    // The list runs oldest first and opens on the newest message, on the
    // bottom row of the last page.
    assert_eq!(shown.first().unwrap(), "message02");
    assert_eq!(shown.last().unwrap(), "message11");
    // Walking up to the oldest message scrolls the selection into view.
    for _ in 0..11 {
        press(&mut app, &tx, KeyCode::Up);
    }
    let shown = draw_menu(&mut app, 30);
    assert_eq!(shown.first().unwrap(), "message00");
    assert_eq!(shown.last().unwrap(), "message09");
    // Wrapping to the newest message restores the last viewport.
    press(&mut app, &tx, KeyCode::Up);
    assert_eq!(draw_menu(&mut app, 30).last().unwrap(), "message11");
    press(&mut app, &tx, KeyCode::Down);
    assert_eq!(draw_menu(&mut app, 30).first().unwrap(), "message00");
    press(&mut app, &tx, KeyCode::Enter);
    assert_eq!(app.editor.lines(), &["message00"]);
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::Rewind { index: 0 }
    ));
}

#[test]
fn rewinding_drops_errors_anchored_after_the_selected_message() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = super::render_test::app();
    app.state.items = history()[..2].to_vec();
    app.record_error("error before the second turn".into());
    app.state.items = history();
    app.record_error("error between the second and third turns".into());
    assert_eq!(app.diagnostics.len(), 2);
    assert!(
        super::render_test::rendered_screen(&mut app)
            .contains("error between the second and third turns")
    );

    assert!(super::rewind::open(&mut app));
    draw_menu(&mut app, 30);
    press(&mut app, &tx, KeyCode::Up);
    press(&mut app, &tx, KeyCode::Enter);
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::Rewind { index: 1 }
    ));
    assert_eq!(app.editor.lines(), &["second"]);

    // The core truncates the conversation to the messages before the rewind
    // target and hands its text back to the editor.
    let mut rewound = app.state.clone();
    rewound.items.truncate(2);
    rewound.restored_input = Some("second".into());
    // A change notification can carry the truncated conversation before the
    // rewind acknowledgement: the shorter turn count alone must drop the error.
    app.update(Update::State(rewound.clone()));
    assert_eq!(app.diagnostics.len(), 1);
    app.update(Update::Applied(Action::Rewind, rewound));

    let screen = super::render_test::rendered_screen(&mut app);
    assert_eq!(
        app.diagnostics.len(),
        1,
        "the error after the rewound message described a removed turn"
    );
    assert_eq!(app.diagnostics[0].item.text, "error before the second turn");
    assert!(screen.contains("error before the second turn"));
    assert!(!screen.contains("error between the second and third turns"));
    assert_eq!(app.editor.lines(), &["second"]);
}

#[test]
fn paging_flips_whole_pages_and_keeps_the_selection_on_its_screen_row() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = super::render_test::app();
    app.state.items = (0..30)
        .map(|index| item("user", &format!("message{index:02}")))
        .collect();
    assert!(super::rewind::open(&mut app));
    draw_menu(&mut app, 30);
    // Move off the bottom row: paging should preserve this screen row.
    for _ in 0..2 {
        press(&mut app, &tx, KeyCode::Up);
    }
    draw_menu(&mut app, 30);
    press(&mut app, &tx, KeyCode::PageUp);
    let shown = draw_menu(&mut app, 30);
    assert_eq!(shown.first().unwrap(), "message10");
    assert_eq!(shown.last().unwrap(), "message19");
    press(&mut app, &tx, KeyCode::PageUp);
    let shown = draw_menu(&mut app, 30);
    assert_eq!(shown.first().unwrap(), "message00");
    assert_eq!(shown.last().unwrap(), "message09");
    press(&mut app, &tx, KeyCode::PageDown);
    assert_eq!(draw_menu(&mut app, 30).first().unwrap(), "message10");
    assert_eq!(app.scroll_from_bottom, 0);
    assert!(rx.try_recv().is_err());
    press(&mut app, &tx, KeyCode::Enter);
    // Row eight of the middle page is the user message with index 17.
    assert_eq!(app.editor.lines(), &["message17"]);
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::Rewind { index: 17 }
    ));
}

#[test]
fn paging_clamps_at_boundaries_for_full_partial_and_short_lists() {
    use KeyCode::{PageDown, PageUp};
    // PageUp walks toward older messages, PageDown toward newer ones; both
    // clamp on the end of the list instead of wrapping.
    let cases: &[(usize, &[KeyCode], usize)] = &[
        (30, &[PageDown, PageDown], 29),
        (30, &[PageUp, PageUp, PageUp, PageUp], 0),
        (30, &[PageUp, PageUp, PageUp, PageDown], 10),
        (23, &[PageUp, PageUp], 9),
        (23, &[PageUp, PageUp, PageUp], 0),
        (3, &[PageUp, PageUp], 0),
        (3, &[PageUp, PageDown, PageDown], 2),
        (1, &[PageUp, PageDown], 0),
    ];
    for &(count, keys, expected) in cases {
        let (tx, mut rx) = mpsc::channel(8);
        let mut app = super::render_test::app();
        app.state.items = (0..count)
            .map(|index| item("user", &format!("message{index:02}")))
            .collect();
        assert!(super::rewind::open(&mut app));
        draw_menu(&mut app, 30);
        for &key in keys {
            press(&mut app, &tx, key);
            let shown = draw_menu(&mut app, 30);
            assert_eq!(shown.len(), count.min(10));
            assert_eq!(app.scroll_from_bottom, 0);
            assert!(rx.try_recv().is_err());
        }
        press(&mut app, &tx, KeyCode::Enter);
        assert_eq!(app.editor.lines(), &[format!("message{expected:02}")]);
        assert!(
            matches!(
                rx.try_recv().unwrap(),
                Command::Rewind { index } if index == expected
            ),
            "count={count}, keys={keys:?}"
        );
    }
}

#[test]
fn paging_uses_the_visible_row_count_after_terminal_resizes() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = super::render_test::app();
    app.state.items = (0..40)
        .map(|index| item("user", &format!("message{index:02}")))
        .collect();
    assert!(super::rewind::open(&mut app));
    let rows = draw_menu(&mut app, 8).len();
    assert!(rows > 0 && rows < 10);
    press(&mut app, &tx, KeyCode::PageUp);
    let shown = draw_menu(&mut app, 8);
    assert_eq!(
        shown.first().unwrap(),
        &format!("message{:02}", 40 - 2 * rows)
    );
    assert_eq!(shown.len(), rows);
    // Growing the viewport updates the page step to ten, not the old height.
    assert_eq!(draw_menu(&mut app, 30).len(), 10);
    press(&mut app, &tx, KeyCode::PageUp);
    let shown = draw_menu(&mut app, 30);
    let expected = 29 - rows;
    assert_eq!(shown.len(), 10);
    assert!(
        shown.contains(&format!("message{expected:02}")),
        "{shown:?}"
    );
    assert_eq!(app.scroll_from_bottom, 0);
    assert!(rx.try_recv().is_err());
    press(&mut app, &tx, KeyCode::Enter);
    assert_eq!(app.editor.lines(), &[format!("message{expected:02}")]);
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::Rewind { index } if index == expected
    ));
}

#[test]
fn menu_shrinks_to_the_available_height_and_keeps_the_selection_visible() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = super::render_test::app();
    app.state.items = (0..12)
        .map(|index| item("user", &format!("message{index:02}")))
        .collect();
    assert!(super::rewind::open(&mut app));
    // Walk to the oldest message, the far end of the list.
    for _ in 0..11 {
        press(&mut app, &tx, KeyCode::Up);
    }
    let shown = draw_menu(&mut app, 8);
    assert!(app.menu_region.height < 11);
    assert_eq!(super::rewind::popup(&app).height, app.menu_region.height);
    assert_eq!(shown.first().unwrap(), "message00");
    // Growing the terminal keeps the same selected message in view.
    assert_eq!(draw_menu(&mut app, 30).first().unwrap(), "message00");
}

#[test]
fn double_escape_opens_the_picker_and_never_interrupts_generation() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = super::render_test::app();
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
    let mut app = super::render_test::app();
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
    let mut app = super::render_test::app();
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
    let mut app = super::render_test::app();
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
    let mut app = super::render_test::app();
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
    let mut app = super::render_test::app();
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
    let mut app = super::render_test::app();
    app.state.items = history();
    app.editor.insert_str("/rewind");
    press(&mut app, &tx, KeyCode::Enter);
    // The command is consumed and the picker opens on the newest message.
    assert!(app.rewind.is_some());
    assert_eq!(app.editor.lines().join("\n"), "");
    // Entries run oldest first, so one step up from the newest is the second message.
    press(&mut app, &tx, KeyCode::Up);
    press(&mut app, &tx, KeyCode::Enter);
    assert!(app.rewind.is_none());
    assert_eq!(app.editor.lines().join("\n"), "second");
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::Rewind { index: 1 }
    ));
}

#[test]
fn rewind_restores_long_messages_as_plain_editable_text() {
    for text in ["line\n".repeat(12), "x".repeat(1001)] {
        let (tx, mut rx) = mpsc::channel(8);
        let mut app = super::render_test::app();
        app.state.items = vec![item("user", &text)];
        assert!(super::rewind::open(&mut app));
        press(&mut app, &tx, KeyCode::Enter);

        assert_eq!(app.editor.lines().join("\n"), text);
        assert_eq!(app.editor.expanded_text(), text);
        assert!(matches!(
            rx.try_recv().unwrap(),
            Command::Rewind { index: 0 }
        ));

        press(&mut app, &tx, KeyCode::Char('!'));
        assert_eq!(app.editor.lines().join("\n"), format!("{text}!"));
        assert_eq!(app.editor.expanded_text(), format!("{text}!"));
    }
}

#[test]
fn escape_closes_the_picker_without_cancelling_or_touching_the_draft() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = super::render_test::app();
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
    let mut app = super::render_test::app();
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
    let mut app = super::render_test::app();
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

#[test]
fn rewinding_restores_cached_image_attachments_and_warns_when_missing() {
    use crate::protocol::UserImage;
    let directory = tempfile::tempdir().unwrap();
    let bytes = b"GIF89a".to_vec();
    let url = crate::core::images::data_url(&bytes, "image/gif");
    let file = crate::core::images::asset_name(&url).unwrap();
    crate::core::images::write_asset(directory.path(), &url, &bytes).unwrap();

    let (tx, mut rx) = mpsc::channel(8);
    let mut app = super::render_test::app();
    app.images_dir = directory.path().to_path_buf();
    let mut entry = item("user", "inspect [image #1]");
    entry.images = vec![UserImage {
        file: file.clone(),
        placeholder: "[image #1]".into(),
    }];
    app.state.items = vec![entry.clone()];

    assert!(super::rewind::open(&mut app));
    press(&mut app, &tx, KeyCode::Enter);
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::Rewind { index: 0 }
    ));
    assert_eq!(app.editor.lines().join("\n"), "inspect [image #1]");

    let mut rewound = app.state.clone();
    rewound.items.clear();
    app.update(Update::Applied(Action::Rewind, rewound));
    press(&mut app, &tx, KeyCode::Enter);
    let super::Command::PromptContent(content) = rx.try_recv().unwrap() else {
        panic!("expected rewound prompt content");
    };
    assert_eq!(content.text, "inspect [image #1]");
    assert_eq!(content.attachments.len(), 1);
    assert_eq!(content.attachments[0]["image_url"]["url"], url);

    std::fs::remove_file(directory.path().join(&file)).unwrap();
    let mut app = super::render_test::app();
    app.images_dir = directory.path().to_path_buf();
    app.state.items = vec![entry];
    assert!(super::rewind::open(&mut app));
    press(&mut app, &tx, KeyCode::Enter);
    assert_eq!(app.notice(Instant::now()), Some("Image file missing"));
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::Rewind { index: 0 }
    ));
    press(&mut app, &tx, KeyCode::Enter);
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::Prompt(text) if text == "inspect [image #1]"
    ));
}
