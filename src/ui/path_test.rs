use super::{
    Update, render,
    render_test::{app, screen},
};
use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend};
use unicode_width::UnicodeWidthStr;

fn mouse(kind: MouseEventKind, x: u16, y: u16) -> Event {
    Event::Mouse(MouseEvent {
        kind,
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    })
}

fn wheel(app: &mut super::App, kind: MouseEventKind, times: usize) {
    let (commands, _) = tokio::sync::mpsc::channel(8);
    for _ in 0..times {
        app.handle(mouse(kind, 10, 29), &commands);
    }
}

fn directory_row(terminal: &Terminal<TestBackend>, row: u16) -> String {
    screen(terminal)
        .lines()
        .nth(usize::from(row))
        .unwrap()
        .to_owned()
}

#[test]
fn branch_clicks_copy_only_the_full_branch_even_with_a_scrolled_path() {
    let (commands, _) = tokio::sync::mpsc::channel(8);
    for (path, branch, width) in [
        ("/core/project".to_owned(), "feature/menu", 60),
        (format!("/{}", "x".repeat(120)), "功能/菜单", 30),
        ("/project".to_owned(), "very-long-branch-name", 12),
    ] {
        let mut app = app();
        app.state.cwd = path.clone();
        app.git_branch = Some(branch.into());
        let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
        for scrolled in [false, true] {
            if scrolled {
                app.path_scroll = app.path_limit;
            }
            terminal
                .draw(|frame| render::render(frame, &mut app))
                .unwrap();
            let target = app.branch_area;
            assert!(!target.is_empty());
            for x in target.x..target.right() {
                app.clipboard = None;
                app.handle(
                    mouse(MouseEventKind::Down(MouseButton::Left), x, target.y),
                    &commands,
                );
                app.handle(
                    mouse(MouseEventKind::Up(MouseButton::Left), x, target.y),
                    &commands,
                );
                assert_eq!(app.clipboard.as_deref(), Some(branch));
            }
            if target.x > app.path_area.x + 1 {
                app.clipboard = None;
                let x = app.path_area.x;
                app.handle(
                    mouse(MouseEventKind::Down(MouseButton::Left), x, target.y),
                    &commands,
                );
                app.handle(
                    mouse(MouseEventKind::Up(MouseButton::Left), x, target.y),
                    &commands,
                );
                assert_eq!(
                    app.clipboard.as_deref(),
                    Some(super::display::path_text(&path).as_ref())
                );
            }
        }
    }
}

#[test]
fn exit_confirmation_replaces_the_path_and_expires_without_copy_targets() {
    use crossterm::event::{KeyCode, KeyEvent};
    let mut app = app();
    app.git_branch = Some("main".into());
    let (commands, _) = tokio::sync::mpsc::channel(8);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let original = directory_row(&terminal, 23);
    assert!(!app.handle(
        Event::Key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL)),
        &commands
    ));
    let deadline = app.exit_until.unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(directory_row(&terminal, 23).contains("Press Ctrl+D again to exit"));
    assert_eq!(app.path_text_width, 0);
    assert!(app.branch_area.is_empty());
    app.handle(
        mouse(MouseEventKind::Down(MouseButton::Left), 5, 23),
        &commands,
    );
    app.handle(
        mouse(MouseEventKind::Up(MouseButton::Left), 5, 23),
        &commands,
    );
    assert!(app.clipboard.is_none());
    // Even a selection snapshot taken while the hint is visible must expire.
    app.handle(
        mouse(MouseEventKind::Down(MouseButton::Left), 5, 23),
        &commands,
    );
    app.handle(
        mouse(MouseEventKind::Drag(MouseButton::Left), 8, 23),
        &commands,
    );
    assert!(app.selection.frozen().is_some());
    app.tick(deadline, &commands);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(directory_row(&terminal, 23), original);
    assert!(app.exit_until.is_none());
}

#[test]
fn path_keeps_the_leaf_visible_and_reserves_the_branch_width() {
    let mut app = app();
    app.state.cwd = format!("/{}", "x".repeat(120));
    app.git_branch = Some("main".into());
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    // 100 columns, one column of padding and 7 columns of branch leave 92 for the path,
    // which starts at its leaf: the left edge is hidden behind an ellipsis.
    let row = directory_row(&terminal, 29);
    assert_eq!(row, format!(" …{} (main)", "x".repeat(91)));
    assert_eq!(UnicodeWidthStr::width(row.as_str()), 100);

    // Scrolling up moves the window back one column per report.
    wheel(&mut app, MouseEventKind::ScrollUp, 10);
    assert_eq!(app.scroll_from_bottom, 0);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(
        directory_row(&terminal, 29),
        format!(" …{}… (main)", "x".repeat(90))
    );

    // Over-scrolling stops at the root instead of drifting past it.
    wheel(&mut app, MouseEventKind::ScrollUp, 100);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(
        directory_row(&terminal, 29),
        format!(" {}{}… (main)", std::path::MAIN_SEPARATOR, "x".repeat(90))
    );
    assert_eq!(app.path_scroll, 29);

    // Scrolling down returns to the leaf and stops there.
    wheel(&mut app, MouseEventKind::ScrollDown, 100);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(
        directory_row(&terminal, 29),
        format!(" …{} (main)", "x".repeat(91))
    );
    assert_eq!(app.path_scroll, 0);
}

#[test]
fn path_with_ligatures_keeps_the_leaf_and_scrolls_to_the_root() {
    let mut app = app();
    app.state.cwd = "/لا/leaf".into();
    app.git_branch = Some("main".into());
    let mut terminal = Terminal::new(TestBackend::new(13, 30)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(directory_row(&terminal, 29), " …leaf (main)");
    assert_eq!(app.path_limit, 3);

    wheel(&mut app, MouseEventKind::ScrollUp, 100);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(
        directory_row(&terminal, 29),
        format!(" {}… (main)", super::display::path_text("/لا/"))
    );
    assert_eq!(app.path_scroll, 3);

    wheel(&mut app, MouseEventKind::ScrollDown, 100);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(directory_row(&terminal, 29), " …leaf (main)");
    assert_eq!(app.path_scroll, 0);
}

#[test]
fn path_wheel_scrolling_stays_on_the_path_row() {
    let mut app = app();
    app.state.cwd = format!("/{}", "x".repeat(120));
    let (commands, _) = tokio::sync::mpsc::channel(8);
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    // Above the path row the wheel still scrolls the message viewport.
    app.handle(mouse(MouseEventKind::ScrollUp, 5, 10), &commands);
    let step = super::mouse::wheel_lines() as usize;
    assert_eq!(app.scroll_from_bottom, step);
    assert_eq!(app.path_scroll, 0);
    // On the path row it moves the path and leaves the messages alone.
    app.handle(mouse(MouseEventKind::ScrollUp, 5, 29), &commands);
    assert_eq!(app.path_scroll, 1);
    assert_eq!(app.scroll_from_bottom, step);
}

#[test]
fn clicking_the_blank_tail_of_the_path_row_does_not_copy() {
    let mut app = app();
    let (commands, _) = tokio::sync::mpsc::channel(8);
    let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let label = super::display::path_text("/core/project");
    assert!(
        directory_row(&terminal, 23)
            .trim_end()
            .ends_with(label.as_ref())
    );
    // The label starts after one padding column; the rest of the row is blank.
    assert_eq!(app.path_area.x, 1);
    let first_blank = app.path_area.x + UnicodeWidthStr::width(label.as_ref()) as u16;
    for x in [first_blank, first_blank + 1, 59] {
        app.handle(
            mouse(MouseEventKind::Down(MouseButton::Left), x, 23),
            &commands,
        );
        app.handle(
            mouse(MouseEventKind::Up(MouseButton::Left), x, 23),
            &commands,
        );
        assert_eq!(app.clipboard, None, "column {x} is blank");
    }
    // The last character column still copies the complete path.
    app.handle(
        mouse(MouseEventKind::Down(MouseButton::Left), first_blank - 1, 23),
        &commands,
    );
    app.handle(
        mouse(MouseEventKind::Up(MouseButton::Left), first_blank - 1, 23),
        &commands,
    );
    assert_eq!(app.clipboard.as_deref(), Some(label.as_ref()));
}

#[test]
fn clicking_the_path_copies_the_complete_path() {
    let mut app = app();
    let (commands, _) = tokio::sync::mpsc::channel(8);
    let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    app.handle(
        mouse(MouseEventKind::Down(MouseButton::Left), 3, 23),
        &commands,
    );
    app.handle(
        mouse(MouseEventKind::Up(MouseButton::Left), 3, 23),
        &commands,
    );
    assert_eq!(
        app.clipboard.as_deref(),
        Some(super::display::path_text("/core/project").as_ref())
    );

    // A clipped row still copies every character, never the visible window.
    app.clipboard = None;
    app.state.cwd = format!("/{}/leaf", "x".repeat(120));
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(directory_row(&terminal, 23).contains('…'));
    app.handle(
        mouse(MouseEventKind::Down(MouseButton::Left), 3, 23),
        &commands,
    );
    app.handle(
        mouse(MouseEventKind::Up(MouseButton::Left), 3, 23),
        &commands,
    );
    let copied = app.clipboard.take().unwrap();
    assert!(
        copied.ends_with(super::display::path_text("/leaf").as_ref()),
        "{copied}"
    );
    assert!(!copied.contains('…'), "{copied}");
    assert_eq!(copied.matches('x').count(), 120);

    // The row shortens the home directory on Unix, but the clipboard keeps the real path.
    #[cfg(not(windows))]
    if let Some(home) = dirs::home_dir() {
        app.clipboard = None;
        app.state.cwd = home.join("project/deep").to_string_lossy().into_owned();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        assert!(directory_row(&terminal, 23).contains("~/project/deep"));
        app.handle(
            mouse(MouseEventKind::Down(MouseButton::Left), 3, 23),
            &commands,
        );
        app.handle(
            mouse(MouseEventKind::Up(MouseButton::Left), 3, 23),
            &commands,
        );
        assert_eq!(app.clipboard.as_deref(), Some(app.state.cwd.as_str()));
    }
}

#[test]
fn short_paths_ignore_horizontal_scrolling_and_keep_the_branch_adjacent() {
    let mut app = app();
    app.git_branch = Some("feature/menu".into());
    let (commands, _) = tokio::sync::mpsc::channel(8);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(
        directory_row(&terminal, 23).trim_end(),
        format!(
            " {} (feature/menu)",
            super::display::path_text("/core/project")
        )
    );
    for kind in [MouseEventKind::ScrollUp, MouseEventKind::ScrollDown] {
        app.handle(mouse(kind, 3, 23), &commands);
    }
    assert_eq!(app.path_scroll, 0);
    assert_eq!(app.path_limit, 0);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(
        directory_row(&terminal, 23).trim_end(),
        format!(
            " {} (feature/menu)",
            super::display::path_text("/core/project")
        )
    );
}

#[cfg(windows)]
#[test]
fn windows_directory_row_and_copy_hide_verbatim_prefix_without_changing_cwd() {
    let mut app = app();
    app.state.cwd = r"\\?\Z:\Sparrow UI\project".into();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(
        directory_row(&terminal, 23).trim_end(),
        r" Z:\Sparrow UI\project"
    );
    assert_eq!(app.full_path(), r"Z:\Sparrow UI\project");
    assert_eq!(app.state.cwd, r"\\?\Z:\Sparrow UI\project");
}

#[cfg(windows)]
#[test]
fn windows_directory_row_shows_full_path_with_backslashes_and_no_tilde() {
    let mut app = app();
    app.state.cwd = r"C:/Users/lwq/dev/project".into();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(
        directory_row(&terminal, 23).trim_end(),
        r" C:\Users\lwq\dev\project"
    );
    assert_eq!(app.full_path(), r"C:\Users\lwq\dev\project");

    if let Some(home) = dirs::home_dir() {
        let (commands, _) = tokio::sync::mpsc::channel(8);
        app.clipboard = None;
        let target = home.join(r"dev\project");
        app.state.cwd = target.to_string_lossy().into_owned();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let expected = super::display::path_text(&app.state.cwd);
        let row = directory_row(&terminal, 23);
        assert!(row.contains(expected.as_ref()));
        assert!(!row.contains('~'));
        app.handle(
            mouse(MouseEventKind::Down(MouseButton::Left), 3, 23),
            &commands,
        );
        app.handle(
            mouse(MouseEventKind::Up(MouseButton::Left), 3, 23),
            &commands,
        );
        assert_eq!(app.clipboard.as_deref(), Some(app.state.cwd.as_str()));
    }
}

#[test]
fn changing_directory_resets_the_path_scroll() {
    let mut app = app();
    app.state.cwd = format!("/{}", "x".repeat(120));
    app.git_branch = Some("main".into());
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    wheel(&mut app, MouseEventKind::ScrollUp, 5);
    assert_eq!(app.path_scroll, 5);
    let mut state = app.state.clone();
    state.cwd = "/another/project".into();
    app.update(Update::State(state));
    assert_eq!(app.path_scroll, 0);
    assert!(app.git_branch.is_none());
}

#[test]
fn full_access_warning_sits_at_the_right_of_the_path_row_with_a_two_column_gap() {
    use super::theme::{Role, Theme};
    let mut app = app();
    app.git_branch = Some("main".into());
    app.state.full_access = true;
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let row = directory_row(&terminal, 23);
    let warning = row.rfind("Full Access").unwrap();
    assert!(row[..warning].ends_with("  "), "{row:?}");
    assert!(row.trim_end().ends_with("Full Access"));
    assert!(row[..warning].contains(" (main)"));
    assert_eq!(UnicodeWidthStr::width(row.as_str()), 80);
    let x = warning as u16;
    assert_eq!(
        terminal.backend().buffer()[(x, 23)].fg,
        Theme::style(Role::FullAccess).fg.unwrap()
    );

    // Full Access is a label, not part of the path copy target.
    let (commands, _) = tokio::sync::mpsc::channel(8);
    app.handle(
        mouse(MouseEventKind::Down(MouseButton::Left), x, 23),
        &commands,
    );
    app.handle(
        mouse(MouseEventKind::Up(MouseButton::Left), x, 23),
        &commands,
    );
    assert!(app.clipboard.is_none());

    app.state.full_access = false;
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(!directory_row(&terminal, 23).contains("Full Access"));

    // Narrow rows clip either label safely instead of panicking or overflowing.
    app.state.full_access = true;
    app.state.cwd = format!("/{}", "x".repeat(120));
    for width in [1, 2, 5, 10, 11, 12, 13, 20, 40] {
        terminal = Terminal::new(TestBackend::new(width, 8)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let row = directory_row(&terminal, 7);
        assert_eq!(UnicodeWidthStr::width(row.as_str()), usize::from(width));
        assert!(app.path_text_width <= width);
    }
}
