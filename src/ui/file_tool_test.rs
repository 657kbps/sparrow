use super::{
    message::MessageBlock,
    message_layout::Join,
    render,
    render_test::{app, screen},
    source_map::Row,
    theme::{Role, Theme},
    tool,
};
use crate::protocol::{ConversationItem, FilePreview};
use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use tokio::sync::mpsc;

fn content(name: &str, text: &str, start_line: usize) -> ConversationItem {
    let mut item: ConversationItem = serde_json::from_value(json!({
        "kind":"toolCall", "text":"file.txt", "toolName":name,
        "command":"file.txt", "status":"success", "output":"STATUS ONLY"
    }))
    .unwrap();
    item.file_preview = Some(FilePreview::Content {
        text: text.into(),
        start_line,
    });
    item
}

fn mouse(app: &mut super::App, kind: MouseEventKind, x: u16, y: u16) {
    let (commands, _) = mpsc::channel(8);
    app.handle(
        Event::Mouse(MouseEvent {
            kind,
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        }),
        &commands,
    );
}

#[test]
fn number_columns_use_the_largest_visible_line_number_without_minimum_padding() {
    for name in ["read", "write"] {
        for (start, expected) in [
            (1, ["1  ", "2  "]),
            (9, [" 9  ", "10  "]),
            (99, [" 99  ", "100  "]),
            (999, [" 999  ", "1000  "]),
        ] {
            let block = MessageBlock::new(&content(name, "first\nsecond", start), 76, true, 0);
            assert_eq!(block.gutter[0].to_string(), expected[0]);
            assert_eq!(block.gutter[1].to_string(), expected[1]);
            assert_eq!(usize::from(block.body_inset), 2 + expected[0].len());
        }
    }
}

#[test]
fn file_content_keeps_blank_edge_lines_indentation_and_actual_read_offsets() {
    let item = content("read", "\n  indented  \n\nlast\n\n", 98);
    assert_eq!(tool::output(&item), "\n  indented  \n\nlast\n\n");
    let block = MessageBlock::new(&item, 76, true, 0);
    assert_eq!(block.rows(), 5);
    assert_eq!(
        block
            .gutter
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        [" 98  ", " 99  ", "100  ", "101  ", "102  "]
    );
    assert_eq!(block.line(1).to_string(), "  indented  ");
    assert!(matches!(block.source.as_ref().unwrap().row(0), Row::Blank));
    assert!(matches!(
        block.source.as_ref().unwrap().row(1),
        Row::Line("  indented", 1)
    ));
}

#[test]
fn read_truncation_notice_is_visible_but_never_counted_as_a_file_line() {
    let mut item = content("read", "first\nsecond\n", 10);
    for notice in [
        "[Output truncated. Continue with offset=12.]",
        "[Output truncated. Reached the 16 KiB byte limit. Continue with offset=12.]",
        "[Output truncated. Reached the 500-line safety limit. Continue with offset=12.]",
    ] {
        item.output = Some(format!("first\nsecond\n\n{notice}"));
        let block = MessageBlock::new(&item, 140, true, 0);
        assert_eq!(block.gutter[0].to_string(), "10  ");
        assert_eq!(block.gutter[1].to_string(), "11  ");
        assert_eq!(block.gutter[2].to_string(), "    ");
        assert_eq!(block.gutter[3].to_string(), "    ");
        assert_eq!(block.line(3).to_string(), notice);
    }
    item.output = Some("first\nsecond\n[Output truncated]".into());
    let block = MessageBlock::new(&item, 76, true, 0);
    assert_eq!(block.line(3).to_string(), "[Output truncated]");
    assert_eq!(block.gutter[3].to_string(), "    ");
}

#[test]
fn file_wrapping_keeps_the_gutter_fixed_and_only_numbers_logical_lines() {
    let item = content("read", "ABCDEFGHI\nsecond", 1);
    let block = MessageBlock::new(&item, 10, true, 0);
    assert_eq!(
        block
            .body
            .lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["ABCDE", "FGHI", "secon", "d"]
    );
    assert_eq!(
        block
            .gutter
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["1  ", "   ", "2  ", "   "]
    );
    assert_eq!(
        block.body.joins,
        [Join::Hard, Join::Glue, Join::Hard, Join::Glue]
    );
    assert!(matches!(
        block.source.as_ref().unwrap().row(0),
        Row::Line("ABCDEFGHI", 2)
    ));
    let hidden = MessageBlock::new(&item, 10, false, 0);
    assert!(hidden.body.lines.is_empty());
    assert!(hidden.gutter.is_empty());
    assert!(hidden.source.is_none());
}

#[test]
fn write_preview_contains_every_written_line_not_the_status_or_read_limit() {
    let text = (1..=3000)
        .map(|n| format!("written-{n}\n"))
        .collect::<String>();
    let item = content("write", &text, 1);
    let block = MessageBlock::new(&item, 76, true, 0);
    assert_eq!(tool::output(&item), text);
    assert_eq!(block.rows(), 3000);
    assert_eq!(block.line(2999).to_string(), "written-3000");
    assert_eq!(block.gutter[2999].to_string(), "3000  ");
    assert!(matches!(
        block.source.as_ref().unwrap().row(2999),
        Row::Line("written-3000", 1)
    ));
    for text in ["", "\n", "\n\n", "  \n"] {
        let item = content("write", text, 1);
        let block = MessageBlock::new(&item, 76, true, 0);
        assert_eq!(block.rows(), text.lines().count().max(1));
        assert!(!tool::output(&item).contains("no output"));
    }
}

#[test]
fn edit_diff_tracks_old_and_new_line_numbers_and_colors_without_numbering_metadata() {
    let mut item = content("edit", "", 1);
    item.file_preview = Some(FilePreview::Diff {
        text: concat!(
            "--- a/file.txt\n+++ b/file.txt\n@@ -9,3 +9,4 @@\n",
            " same\n-old\n+new\n+extra\n tail\n",
            "\\ No newline at end of file\n@@ -30 +31 @@\n-last\n+final\n"
        )
        .into(),
    });
    let block = MessageBlock::new(&item, 76, true, 0);
    assert_eq!(
        block
            .gutter
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        [
            "       ", "       ", "       ", " 9  9  ", "10     ", "   10  ", "   11  ", "11 12  ",
            "       ", "       ", "30     ", "   31  "
        ]
    );
    assert_eq!(block.line(4).to_string(), "old");
    assert_eq!(block.line(4).style, Theme::overlay(Role::DiffRemoved));
    assert_eq!(block.line(4).style.bg, None);
    assert_eq!(block.line(5).to_string(), "new");
    assert_eq!(block.line(5).style, Theme::overlay(Role::DiffAdded));
    assert_eq!(block.line(5).style.bg, None);
    assert_eq!(block.line(3).to_string(), "same");
    assert_eq!(block.line(0).to_string(), "--- a/file.txt");
    assert_eq!(block.line(1).to_string(), "+++ b/file.txt");
    assert!(matches!(
        block.source.as_ref().unwrap().row(4),
        Row::Line("old", 1)
    ));
}

#[test]
fn edit_hides_only_diff_markers_and_preserves_source_indentation_and_signs() {
    let mut item = content("edit", "", 1);
    item.file_preview = Some(FilePreview::Diff {
        text: "@@ -999,2 +999,2 @@\n--old\n++new\n   indented\n".into(),
    });
    let block = MessageBlock::new(&item, 76, true, 0);
    assert_eq!(block.gutter[1].to_string(), " 999       ");
    assert_eq!(block.gutter[2].to_string(), "      999  ");
    assert_eq!(block.gutter[3].to_string(), "1000 1000  ");
    assert_eq!(block.line(1).to_string(), "-old");
    assert_eq!(block.line(2).to_string(), "+new");
    assert_eq!(block.line(3).to_string(), "  indented");
    assert!(matches!(
        block.source.as_ref().unwrap().row(2),
        Row::Line("+new", 1)
    ));
}

#[test]
fn edit_diff_wrapping_does_not_advance_numbers_and_empty_ranges_start_at_one() {
    let mut item = content("edit", "", 1);
    item.file_preview = Some(FilePreview::Diff {
        text: "@@ -0,0 +1,2 @@\n+ABCDEFGHI\n+中文\n".into(),
    });
    let block = MessageBlock::new(&item, 12, true, 0);
    assert_eq!(block.gutter[0].to_string(), "     ");
    let added = block
        .body
        .lines
        .iter()
        .position(|line| line.to_string() == "ABCDE")
        .unwrap();
    assert_eq!(block.gutter[added].to_string(), "  1  ");
    assert_eq!(block.line(added + 1).to_string(), "FGHI");
    assert_eq!(block.gutter[added + 1].to_string(), "     ");
    assert_eq!(block.gutter[added + 2].to_string(), "  2  ");
    assert_eq!(block.line(added + 2).to_string(), "中文");
    for width in 1..40 {
        let block = MessageBlock::new(&item, width, true, 0);
        assert_eq!(block.rows(), block.gutter.len());
        assert!(
            block
                .body
                .lines
                .iter()
                .all(|line| line.width()
                    <= usize::from(width.saturating_sub(block.body_inset).max(1)))
        );
    }
}

#[test]
fn no_op_edit_still_has_a_visible_body_without_fake_line_numbers() {
    let mut item = content("edit", "", 1);
    item.file_preview = Some(FilePreview::Diff {
        text: String::new(),
    });
    let block = MessageBlock::new(&item, 76, true, 0);
    assert_eq!(block.line(0).to_string(), "(no changes)");
    assert_eq!(block.gutter[0].to_string(), "     ");
}

#[test]
fn file_gutter_has_two_spaces_before_content_and_is_safe_when_resized() {
    for name in ["read", "write"] {
        let mut app = app();
        app.state.items = vec![content(name, "first\nsecond", 10)];
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| render::render(f, &mut app)).unwrap();
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 4, 0);
        terminal.draw(|f| render::render(f, &mut app)).unwrap();
        let text = screen(&terminal);
        assert!(
            text.lines().nth(2).unwrap().starts_with("  │ 10  first"),
            "{text}"
        );
        assert!(
            text.lines().nth(3).unwrap().starts_with("  │ 11  second"),
            "{text}"
        );
        assert!(!text.contains("STATUS ONLY"));
        for width in [1, 2, 3, 4, 5, 6, 7, 8, 10, 20, 80] {
            terminal.backend_mut().resize(width, 24);
            terminal
                .resize(ratatui::layout::Rect::new(0, 0, width, 24))
                .unwrap();
            terminal.draw(|f| render::render(f, &mut app)).unwrap();
        }
    }
}

#[test]
fn expanded_edit_draws_old_and_new_columns_without_diff_markers_or_backgrounds() {
    let mut app = app();
    let mut item = content("edit", "", 1);
    item.file_preview = Some(FilePreview::Diff {
        text: "@@ -10 +10 @@\n-old\n+new\n".into(),
    });
    app.state.items = vec![item];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| render::render(f, &mut app)).unwrap();
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 4, 0);
    terminal.draw(|f| render::render(f, &mut app)).unwrap();
    let text = screen(&terminal);
    assert!(
        text.lines().nth(3).unwrap().starts_with("  │ 10     old"),
        "{text}"
    );
    assert!(
        text.lines().nth(4).unwrap().starts_with("  │    10  new"),
        "{text}"
    );
    assert_eq!(
        terminal.backend().buffer()[(11, 3)].fg,
        Theme::style(Role::DiffRemoved).fg.unwrap()
    );
    assert_eq!(
        terminal.backend().buffer()[(11, 4)].fg,
        Theme::style(Role::DiffAdded).fg.unwrap()
    );
    for y in [3, 4] {
        assert_eq!(
            terminal.backend().buffer()[(11, y)].bg,
            Theme::tool().bg.unwrap()
        );
    }
}

#[test]
fn selecting_diff_rows_copies_text_without_hidden_change_markers_or_numbers() {
    let mut app = app();
    let mut item = content("edit", "", 1);
    item.file_preview = Some(FilePreview::Diff {
        text: "@@ -10,2 +10,2 @@\n-old\n+new\n tail\n".into(),
    });
    app.state.items = vec![item];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| render::render(f, &mut app)).unwrap();
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 4, 0);
    terminal.draw(|f| render::render(f, &mut app)).unwrap();
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 2, 3);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 20, 5);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 20, 5);
    assert_eq!(app.clipboard.take().as_deref(), Some("old\nnew\ntail"));
}

#[test]
fn selecting_file_rows_copies_content_without_line_numbers_or_border() {
    let mut app = app();
    app.state.items = vec![content("read", "first\nsecond", 10)];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| render::render(f, &mut app)).unwrap();
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 4, 0);
    terminal.draw(|f| render::render(f, &mut app)).unwrap();
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 2, 2);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 20, 3);
    terminal.draw(|f| render::render(f, &mut app)).unwrap();
    for y in [2, 3] {
        for x in 2..8 {
            assert!(
                !terminal.backend().buffer()[(x, y)]
                    .modifier
                    .contains(ratatui::style::Modifier::REVERSED),
                "file border, numbers and spacing must not be selected at ({x}, {y})"
            );
        }
        assert!(
            terminal.backend().buffer()[(8, y)]
                .modifier
                .contains(ratatui::style::Modifier::REVERSED)
        );
    }
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 20, 3);
    assert_eq!(app.clipboard.take().as_deref(), Some("first\nsecond"));
    terminal.draw(|f| render::render(f, &mut app)).unwrap();
    assert!(screen(&terminal).contains("- Read"));
}
