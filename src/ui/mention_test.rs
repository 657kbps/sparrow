use super::{App, Command, Update, render, render_test::app};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use ratatui_textarea::CursorMove;
use tokio::sync::mpsc;

fn wait_for_search(app: &mut App) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        super::mention::sync(app);
        if !app.mention.searching() {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "mention search timed out"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

fn press(app: &mut App, tx: &mpsc::Sender<Command>, code: KeyCode) {
    wait_for_search(app);
    assert!(!app.handle(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), tx));
}

fn mouse(
    app: &mut App,
    tx: &mpsc::Sender<Command>,
    kind: crossterm::event::MouseEventKind,
    x: u16,
    y: u16,
) {
    assert!(!app.handle(
        Event::Mouse(crossterm::event::MouseEvent {
            kind,
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        }),
        tx
    ));
}

fn screen(terminal: &Terminal<TestBackend>) -> String {
    terminal
        .backend()
        .buffer()
        .content
        .chunks(usize::from(terminal.backend().buffer().area.width))
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn draw(app: &mut App) -> Terminal<TestBackend> {
    wait_for_search(app);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|frame| render::render(frame, app)).unwrap();
    terminal
}

/// The menu paints its edge and entries inside its own popup, so only the
/// popup rows can say whether the file menu is on screen.
fn menu_shown(app: &mut App) -> bool {
    let terminal = draw(app);
    let popup = super::mention::popup(app);
    !popup.is_empty()
        && (popup.y..popup.bottom()).any(|y| {
            (popup.x..popup.right()).any(|x| terminal.backend().buffer()[(x, y)].symbol() != " ")
        })
}

/// The trimmed popup rows: the leaf name column and the muted parent folder.
fn rows(app: &mut App) -> Vec<String> {
    let terminal = draw(app);
    let menu = super::mention::popup(app);
    screen(&terminal)
        .lines()
        .skip(usize::from(menu.y + 1))
        .take(usize::from(menu.height.saturating_sub(1)))
        .map(|line| line.trim().to_owned())
        .collect()
}

fn tree() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for folder in ["docs", "src/deep", "notes"] {
        std::fs::create_dir_all(dir.path().join(folder)).unwrap();
    }
    for file in [
        "readme.md",
        "src/main.rs",
        "src/deep/note.md",
        "notes/todo.txt",
    ] {
        std::fs::write(dir.path().join(file), "").unwrap();
    }
    dir
}

fn app_in(dir: &tempfile::TempDir) -> App {
    let mut app = app();
    app.state.cwd = dir.path().to_string_lossy().into_owned();
    app
}

#[tokio::test]
async fn at_lists_the_working_directory_folders_first_then_files() {
    let dir = tree();
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app_in(&dir);
    press(&mut app, &tx, KeyCode::Char('@'));
    let names = rows(&mut app)
        .iter()
        .map(|row| row.split_whitespace().next().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(names, ["docs/", "notes/", "src/", "readme.md"]);
    // The popup floats over the message list and ends at the input panel.
    let menu = super::mention::popup(&app);
    assert_eq!(menu.bottom(), app.menu_region.bottom());
    assert!(menu.y >= app.message_area.y && menu.y < app.message_area.bottom());
    assert!(!app.state.busy);
}

#[tokio::test]
async fn typing_deep_searches_the_working_tree_for_folders_and_files() {
    let dir = tree();
    let mut app = app_in(&dir);
    app.editor.insert_str("@note");
    let found = rows(&mut app);
    assert_eq!(found.len(), 3, "{found:?}");
    assert!(found[0].contains("notes/"), "{found:?}");
    assert!(
        found[1].contains("todo.txt") && found[1].contains("notes"),
        "{found:?}"
    );
    // Nested paths match too, with their parent folder in the muted column.
    assert!(
        found[2].contains("note.md") && found[2].contains("src/deep"),
        "{found:?}"
    );
    // Folders are matches just like files.
    app.editor = super::input::draft();
    app.editor.insert_str("@deep");
    let found = rows(&mut app);
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(
        found[0].contains("deep/") && found[0].contains("src"),
        "{found:?}"
    );
    assert!(found[1].contains("note.md"), "{found:?}");
}

#[tokio::test]
async fn arrows_wrap_and_tab_completes_keeping_surrounding_text() {
    let dir = tree();
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app_in(&dir);
    app.editor.insert_str("@");
    press(&mut app, &tx, KeyCode::Up); // Wrap to the last row: readme.md.
    press(&mut app, &tx, KeyCode::Tab);
    assert_eq!(app.editor.lines(), &["@readme.md "]);
    assert!(rx.try_recv().is_err());
    assert!(!menu_shown(&mut app));
    // Completion splices only the @token wherever the cursor sits.
    let mut editor = super::input::draft();
    editor.insert_str("see @ma rest");
    for _ in 0.." rest".len() {
        editor.move_cursor(CursorMove::Back);
    }
    app.editor = editor;
    press(&mut app, &tx, KeyCode::Tab);
    assert_eq!(app.editor.lines(), &["see @src/main.rs rest"]);
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn enter_completes_and_submits_the_completed_message() {
    let dir = tree();
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app_in(&dir);
    app.editor.insert_str("fix @readme");
    press(&mut app, &tx, KeyCode::Enter);
    assert_eq!(app.editor.lines(), &[""]);
    assert!(matches!(rx.try_recv().unwrap(), Command::Prompt(text) if text == "fix @readme.md "));
    assert!(app.pending_prompt);
}

#[tokio::test]
async fn completing_a_folder_keeps_the_menu_open_to_drill_in() {
    let dir = tree();
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app_in(&dir);
    app.editor.insert_str("@");
    press(&mut app, &tx, KeyCode::Down); // docs -> notes -> src
    press(&mut app, &tx, KeyCode::Down);
    press(&mut app, &tx, KeyCode::Tab);
    assert_eq!(app.editor.lines(), &["@src/"]);
    assert!(menu_shown(&mut app));
    assert!(rows(&mut app).iter().any(|row| row.contains("deep/")));
    press(&mut app, &tx, KeyCode::Tab); // Folders first: src/deep/
    assert_eq!(app.editor.lines(), &["@src/deep/"]);
    press(&mut app, &tx, KeyCode::Tab); // The one file below src/deep/
    assert_eq!(app.editor.lines(), &["@src/deep/note.md "]);
    assert!(!menu_shown(&mut app));
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn whitespace_folders_drill_into_children_without_changing_surrounding_text() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("my docs/子 folder")).unwrap();
    std::fs::write(dir.path().join("my docs/子 folder/read me.md"), "").unwrap();
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app_in(&dir);
    app.editor.insert_str("see @my rest");
    for _ in 0..5 {
        app.editor.move_cursor(CursorMove::Back);
    }
    press(&mut app, &tx, KeyCode::Tab);
    assert_eq!(app.editor.lines(), &["see @my docs/ rest"]);
    assert!(menu_shown(&mut app));
    // Narrow the child query after the whitespace-containing parent.
    press(&mut app, &tx, KeyCode::Char('子'));
    press(&mut app, &tx, KeyCode::Tab);
    assert_eq!(app.editor.lines(), &["see @my docs/子 folder/ rest"]);
    assert!(menu_shown(&mut app));
    press(&mut app, &tx, KeyCode::Tab);
    assert_eq!(
        app.editor.lines(),
        &["see @my docs/子 folder/read me.md rest"]
    );
    assert!(!menu_shown(&mut app));
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn completed_folder_bounds_are_discarded_when_its_prefix_changes() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("my docs")).unwrap();
    std::fs::write(dir.path().join("my docs/readme.md"), "").unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app_in(&dir);
    app.editor.insert_str("@my");
    press(&mut app, &tx, KeyCode::Tab);
    assert_eq!(app.editor.lines(), &["@my docs/"]);
    assert!(menu_shown(&mut app));
    assert!(app.editor.undo()); // Undo completion insertion, leaving just @.
    assert!(app.editor.undo()); // Restore @my.
    assert!(menu_shown(&mut app));
    app.editor.insert_str(" rest");
    assert!(!menu_shown(&mut app));
    app.editor = super::input::draft();
    app.editor.insert_str("@my docs/");
    // A different draft must not inherit the old completed-folder bounds.
    assert!(!menu_shown(&mut app));
}

#[tokio::test]
async fn menu_shows_at_most_ten_candidates_and_scrolls_the_rest_into_view() {
    let dir = tempfile::tempdir().unwrap();
    for index in 0..12 {
        std::fs::write(dir.path().join(format!("file{index:02}.txt")), "").unwrap();
    }
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app_in(&dir);
    app.editor.insert_str("@");
    assert_eq!(super::candidate_menu::MAX_ROWS, 10);
    draw(&mut app);
    let menu = super::mention::popup(&app);
    assert_eq!(menu.height, 11);
    // Ten candidates fit below the half-block edge.
    let shown = rows(&mut app);
    assert_eq!(shown.len(), 10, "{shown:?}");
    assert!(shown[0].contains("file00"), "{shown:?}");
    assert!(shown[9].contains("file09"), "{shown:?}");
    assert!(!shown.iter().any(|row| row.contains("file10")), "{shown:?}");
    // The entries past the cap scroll into view as the selection reaches them.
    for _ in 0..11 {
        press(&mut app, &tx, KeyCode::Down);
    }
    let shown = rows(&mut app);
    assert!(shown.iter().any(|row| row.contains("file11")), "{shown:?}");
    assert!(!shown.iter().any(|row| row.contains("file00")), "{shown:?}");
}

#[tokio::test]
async fn paging_flips_the_menu_like_the_session_list_and_spares_the_message_list() {
    let dir = tempfile::tempdir().unwrap();
    for index in 0..30 {
        std::fs::write(dir.path().join(format!("file{index:02}.txt")), "").unwrap();
    }
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app_in(&dir);
    app.state.items = vec![long_message()];
    app.editor.insert_str("@");
    draw(&mut app);
    assert_eq!(super::mention::popup(&app).height, 11);
    // One page down: the view flips and the selection rides along on row zero.
    press(&mut app, &tx, KeyCode::PageDown);
    assert_eq!(app.scroll_from_bottom, 0);
    let shown = rows(&mut app);
    assert!(
        shown[0].contains("file10") && shown[9].contains("file19"),
        "{shown:?}"
    );
    // The last page cannot flip a full page: the selection takes the last entry.
    press(&mut app, &tx, KeyCode::PageDown);
    press(&mut app, &tx, KeyCode::PageDown);
    assert_eq!(app.scroll_from_bottom, 0);
    // Paging back keeps the selection on its screen row.
    press(&mut app, &tx, KeyCode::PageUp);
    let shown = rows(&mut app);
    assert!(
        shown[0].contains("file10") && shown[9].contains("file19"),
        "{shown:?}"
    );
    press(&mut app, &tx, KeyCode::Tab);
    assert_eq!(app.editor.lines(), &["@file19.txt "]);
    assert!(rx.try_recv().is_err());
    // Without a candidate menu the keys scroll the message list again.
    assert!(!menu_shown(&mut app));
    press(&mut app, &tx, KeyCode::PageUp);
    assert_eq!(app.scroll_from_bottom, usize::from(super::SCROLL_LINES));
}

#[tokio::test]
async fn escape_closes_the_menu_without_cancelling_generation() {
    let dir = tree();
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app_in(&dir);
    app.state.busy = true;
    press(&mut app, &tx, KeyCode::Char('@'));
    assert!(menu_shown(&mut app));
    press(&mut app, &tx, KeyCode::Esc);
    assert!(rx.try_recv().is_err());
    assert!(app.state.busy);
    assert_eq!(app.editor.lines(), &["@"]);
    assert!(!menu_shown(&mut app));
    // Streaming updates must not reopen a dismissed menu.
    app.update(Update::State(app.state.clone()));
    assert!(!menu_shown(&mut app));
    press(&mut app, &tx, KeyCode::Esc);
    assert!(rx.try_recv().is_err());
    app.tick(std::time::Instant::now() + super::rewind::TAP_WINDOW, &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::Cancel));
}

#[tokio::test]
async fn escape_still_cancels_generation_when_nothing_matches() {
    let dir = tree();
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app_in(&dir);
    app.state.busy = true;
    app.editor.insert_str("@zzz");
    assert!(!menu_shown(&mut app));
    press(&mut app, &tx, KeyCode::Esc);
    assert!(rx.try_recv().is_err());
    app.tick(std::time::Instant::now() + super::rewind::TAP_WINDOW, &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::Cancel));
    assert_eq!(app.editor.lines(), &["@zzz"]);
}

#[tokio::test]
async fn menu_needs_an_at_token_ending_at_the_cursor() {
    let dir = tree();
    for text in ["hello", "user@example.com", "(@a", "@a b", "see @src mid"] {
        let mut app = app_in(&dir);
        app.editor.insert_str(text);
        assert!(!menu_shown(&mut app), "{text:?}");
    }
    let mut app = app_in(&dir);
    app.editor.insert_str("@src");
    app.editor.move_cursor(CursorMove::Back);
    assert!(!menu_shown(&mut app));
    app.editor.move_cursor(CursorMove::End);
    assert!(menu_shown(&mut app));
    app.pending_prompt = true;
    assert!(!menu_shown(&mut app));
}

fn long_message() -> crate::protocol::ConversationItem {
    let lines = (0..80)
        .map(|index| format!("row{index:03} {}", "X".repeat(60)))
        .collect::<Vec<_>>()
        .join("\n");
    serde_json::from_value(
        serde_json::json!({"kind": "assistant", "text": format!("```\n{lines}\n```")}),
    )
    .unwrap()
}

#[tokio::test]
async fn drag_selection_cannot_copy_the_menu_or_reveal_messages_behind_it() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let dir = tree();
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app_in(&dir);
    app.state.items = vec![long_message()];
    app.editor.insert_str("@");
    draw(&mut app);
    let menu = super::mention::popup(&app);
    mouse(&mut app, &tx, MouseEventKind::Down(MouseButton::Left), 2, 0);
    mouse(
        &mut app,
        &tx,
        MouseEventKind::Drag(MouseButton::Left),
        20,
        menu.bottom() - 1,
    );
    assert!(app.selection.is_dragging());
    mouse(
        &mut app,
        &tx,
        MouseEventKind::Up(MouseButton::Left),
        20,
        menu.bottom() - 1,
    );
    let copied = app.clipboard.take().unwrap();
    assert!(copied.contains("row"));
    assert!(!copied.contains("readme.md") && !copied.contains('▄'));
}
