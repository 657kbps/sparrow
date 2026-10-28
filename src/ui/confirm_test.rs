use super::confirm::Choice;
use super::render_test::{app, screen};
use super::{Action, App, Command, Screen, Update, render};
use crate::protocol::SessionSummary;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use tokio::sync::mpsc;

fn sessions(selected: usize) -> Screen {
    Screen::Sessions {
        entries: ["First", "Second", "Third"]
            .into_iter()
            .map(|title| SessionSummary {
                id: title.to_lowercase(),
                title: title.into(),
                updated_at: 1.0,
            })
            .collect(),
        selected,
        loading: false,
        scroll: 0,
        rows: 0,
    }
}

fn key(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn summary(id: &str) -> SessionSummary {
    SessionSummary {
        id: id.into(),
        title: id.into(),
        updated_at: 1.0,
    }
}

fn listed(app: &App) -> Vec<String> {
    let Screen::Sessions { entries, .. } = &app.screen else {
        panic!("expected the sessions screen");
    };
    entries.iter().map(|entry| entry.id.clone()).collect()
}

fn drawn(app: &mut App, width: u16, height: u16) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| render::render(frame, app)).unwrap();
    terminal
}

#[test]
fn delete_key_opens_a_centered_confirmation_for_the_selected_session() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.screen = sessions(1);
    assert!(!app.handle(key(KeyCode::Delete), &tx));
    assert!(
        rx.try_recv().is_err(),
        "the dialog must not delete right away"
    );
    let confirm = app.confirm.as_ref().expect("confirmation dialog");
    assert_eq!(confirm.id, "second");
    assert_eq!(confirm.choice, Choice::Yes);

    let terminal = drawn(&mut app, 80, 30);
    let area = app.confirm.as_ref().unwrap().area;
    assert_eq!(
        (area.x, area.y),
        ((80 - area.width) / 2, (30 - area.height) / 2)
    );
    assert!(area.height <= 11 && area.width >= 40 && area.width < 80);
    let text = screen(&terminal);
    assert!(text.contains("Delete session?"));
    assert!(text.contains("\"Second\""));
    assert!(text.contains("This cannot be undone."));
    assert!(text.contains("(y) Yes") && text.contains("(n) No"));
    assert!(text.contains("Enter confirm") && text.contains("Esc cancel"));
    // The list stays visible around the dialog.
    assert!(text.contains("First") && text.contains("Third"));

    // The hint sits one blank row below the options.
    let rows: Vec<&str> = text.lines().collect();
    assert!(rows[(area.y + 8) as usize].trim().is_empty());
    assert!(rows[(area.y + 9) as usize].contains("Enter confirm"));

    // The selected option owns a full-width highlight band like the
    // permission dialog; the unselected one keeps the panel background.
    let (bright, panel) = (
        super::theme::Theme::selected().bg.unwrap(),
        super::theme::Theme::panel().bg.unwrap(),
    );
    let buffer = terminal.backend().buffer();
    let (yes_row, no_row) = (area.y + 6, area.y + 7);
    assert_eq!(buffer[(area.x, yes_row)].bg, bright);
    assert_eq!(buffer[(area.x + area.width - 1, yes_row)].bg, bright);
    assert_eq!(
        buffer[(area.x, yes_row)].modifier,
        super::theme::Theme::selected().add_modifier
    );
    assert_eq!(buffer[(area.x, no_row)].bg, panel);

    // The dialog is modal: list keys do not move the selection behind it.
    assert!(!app.handle(key(KeyCode::Down), &tx));
    assert!(app.confirm.is_some());
    assert!(matches!(&app.screen, Screen::Sessions { selected: 1, .. }));
}

#[test]
fn escape_and_n_dismiss_without_deleting() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    for code in [KeyCode::Esc, KeyCode::Char('n')] {
        app.screen = sessions(0);
        assert!(!app.handle(key(KeyCode::Delete), &tx));
        assert!(app.confirm.is_some());
        assert!(!app.handle(key(code), &tx));
        assert!(app.confirm.is_none());
        assert!(rx.try_recv().is_err());
        assert!(
            matches!(&app.screen, Screen::Sessions { entries, .. } if entries.len() == 3),
            "the list keeps every entry"
        );
    }
}

#[test]
fn confirming_deletes_the_session_sends_the_command_and_moves_the_selection() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.screen = sessions(1);
    assert!(!app.handle(key(KeyCode::Delete), &tx));
    assert!(!app.handle(key(KeyCode::Char('y')), &tx));
    assert!(
        matches!(rx.try_recv().unwrap(), Command::DeleteSession(id) if id == "second"),
        "confirming deletes the selected entry"
    );
    assert!(app.confirm.is_none());
    let Screen::Sessions {
        entries, selected, ..
    } = &app.screen
    else {
        panic!("expected the sessions screen");
    };
    assert_eq!(entries.len(), 2);
    // The next entry takes the freed row.
    assert_eq!(*selected, 1);
    assert_eq!(entries[*selected].id, "third");

    // Enter acts on the highlighted option: No dismisses without deleting.
    assert!(!app.handle(key(KeyCode::Delete), &tx));
    assert!(!app.handle(key(KeyCode::Right), &tx));
    assert_eq!(app.confirm.as_ref().unwrap().choice, Choice::No);
    assert!(!app.handle(key(KeyCode::Enter), &tx));
    assert!(app.confirm.is_none());
    assert!(rx.try_recv().is_err());
    assert!(
        matches!(&app.screen, Screen::Sessions { entries, .. } if entries.len() == 2),
        "the dismissed dialog keeps the entry"
    );

    // On the default Yes, Enter confirms; deleting the last entry moves the
    // selection up instead of past the end.
    assert!(!app.handle(key(KeyCode::Delete), &tx));
    assert_eq!(app.confirm.as_ref().unwrap().choice, Choice::Yes);
    assert!(!app.handle(key(KeyCode::Enter), &tx));
    assert!(matches!(rx.try_recv().unwrap(), Command::DeleteSession(id) if id == "third"));
    let Screen::Sessions {
        entries, selected, ..
    } = &app.screen
    else {
        panic!("expected the sessions screen");
    };
    assert_eq!(entries.len(), 1);
    assert_eq!(*selected, 0);
    assert!(rx.try_recv().is_err());
}

#[test]
fn delete_without_an_entry_sends_nothing_and_leaves_the_list_empty() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.screen = Screen::Sessions {
        entries: vec![],
        selected: 0,
        loading: false,
        scroll: 0,
        rows: 0,
    };
    assert!(!app.handle(key(KeyCode::Delete), &tx));
    assert!(app.confirm.is_none());
    assert!(rx.try_recv().is_err());
}

#[test]
fn deleting_while_generating_reports_an_error_instead_of_removing_the_session() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.screen = sessions(0);
    app.state.busy = true;
    assert!(!app.handle(key(KeyCode::Delete), &tx));
    assert!(!app.handle(key(KeyCode::Char('y')), &tx));
    assert!(rx.try_recv().is_err());
    assert!(app.confirm.is_none());
    assert!(matches!(app.screen, Screen::Conversation));
    assert!(
        app.diagnostics
            .last()
            .is_some_and(|message| message.item.text.contains("Wait for the current operation"))
    );
}

#[test]
fn stale_snapshots_never_resurrect_quickly_deleted_sessions() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.screen = sessions(1);
    // Two deletions in quick succession: both rows vanish from the list at once.
    assert!(!app.handle(key(KeyCode::Delete), &tx));
    assert!(!app.handle(key(KeyCode::Char('y')), &tx));
    assert!(!app.handle(key(KeyCode::Delete), &tx));
    assert!(!app.handle(key(KeyCode::Char('y')), &tx));
    assert!(matches!(rx.try_recv().unwrap(), Command::DeleteSession(id) if id == "second"));
    assert!(matches!(rx.try_recv().unwrap(), Command::DeleteSession(id) if id == "third"));
    assert_eq!(listed(&app), ["first"]);

    // The snapshot answering the first deletion was taken before the second
    // deletion committed and still lists "third". Applying it must not bring
    // the row back.
    app.update(Update::Sessions(vec![summary("first"), summary("third")]));
    assert_eq!(listed(&app), ["first"]);

    // The snapshot answering the second deletion confirms the removal.
    app.update(Update::Sessions(vec![summary("first")]));
    assert_eq!(listed(&app), ["first"]);
    assert!(app.pending_delete.is_empty());
}

#[test]
fn a_failed_delete_forgets_its_optimistic_removal() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.screen = sessions(0);
    assert!(!app.handle(key(KeyCode::Delete), &tx));
    assert!(!app.handle(key(KeyCode::Char('y')), &tx));
    assert!(matches!(rx.try_recv().unwrap(), Command::DeleteSession(id) if id == "first"));
    assert!(!app.pending_delete.is_empty());

    // The deletion failed: the entry must not stay filtered forever.
    app.update(Update::Error(Some(Action::Catalog), "disk full".into()));
    assert!(app.pending_delete.is_empty());
    assert!(matches!(app.screen, Screen::Conversation));
    app.screen = sessions(0);
    app.update(Update::Sessions(vec![
        summary("first"),
        summary("second"),
        summary("third"),
    ]));
    assert_eq!(listed(&app), ["first", "second", "third"]);
}

#[test]
fn the_dialog_width_is_capped_and_long_titles_are_ellipsized() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    app.screen = Screen::Sessions {
        entries: vec![SessionSummary {
            id: "long".into(),
            title: "T".repeat(200),
            updated_at: 1.0,
        }],
        selected: 0,
        loading: false,
        scroll: 0,
        rows: 0,
    };
    assert!(!app.handle(key(KeyCode::Delete), &tx));
    let terminal = drawn(&mut app, 100, 30);
    let area = app.confirm.as_ref().unwrap().area;
    assert_eq!(area.width, super::confirm::MAX_WIDTH);
    assert_eq!(area.x, (100 - super::confirm::MAX_WIDTH) / 2);
    // The quoted title stays one line and is cut with an ellipsis.
    let text = screen(&terminal);
    assert!(text.contains("\"TTT"));
    assert!(text.contains("..."));
}

#[test]
fn the_dialog_erases_a_wide_symbol_split_by_its_left_edge() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    // "A" shifts the double-width glyphs onto odd columns so one of them
    // straddles the centered dialog's left edge on every covered row.
    app.screen = Screen::Sessions {
        entries: (0..12)
            .map(|index| SessionSummary {
                id: format!("c{index}"),
                title: format!("A{}", "中".repeat(37)),
                updated_at: 1.0,
            })
            .collect(),
        selected: 0,
        loading: false,
        scroll: 0,
        rows: 0,
    };
    assert!(!app.handle(key(KeyCode::Delete), &tx));
    let terminal = drawn(&mut app, 80, 30);
    let area = app.confirm.as_ref().unwrap().area;
    // Like the Copied toast, the split glyph must be blanked at the edge or
    // the terminal keeps painting its covered half over the dialog background.
    let buffer = terminal.backend().buffer();
    for y in area.y..area.bottom() {
        assert_eq!(buffer[(area.x - 1, y)].symbol(), " ");
    }
    // Only the split column is cleaned; the glyph before it survives.
    assert_eq!(buffer[(area.x - 3, area.y + 1)].symbol(), "中");
}
