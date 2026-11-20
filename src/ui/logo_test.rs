use super::super::{
    Action, App, Update,
    render::render,
    render_test::{app, screen},
};
use super::*;
use crate::protocol::ConversationItem;
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;

fn draw_app(app: &mut App) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|frame| render(frame, app)).unwrap();
    terminal
}

fn message(kind: &str, text: &str) -> ConversationItem {
    serde_json::from_value(json!({"kind": kind, "text": text})).unwrap()
}

#[test]
fn the_wordmark_only_shows_when_it_fits_completely() {
    let wide = WIDTH + HORIZONTAL_PADDING * 2;
    let bounds = Rect::new(0, 0, wide, 200);
    assert!(area(false, bounds).is_empty());
    assert!(
        area(true, Rect::new(0, 0, wide - 1, 200)).is_empty(),
        "a clipped wordmark stays hidden"
    );
    assert_eq!(
        area(true, bounds),
        Rect::new(HORIZONTAL_PADDING, (200 - HEIGHT) / 2, WIDTH, HEIGHT)
    );
    assert!(
        area(true, Rect::new(0, 0, wide, HEIGHT - 1)).is_empty(),
        "too short to fit wordmark"
    );
    assert_eq!(
        area(true, Rect::new(0, 0, wide, HEIGHT)),
        Rect::new(HORIZONTAL_PADDING, 0, WIDTH, HEIGHT)
    );
}

#[test]
fn a_new_session_shows_the_wordmark_and_the_first_message_takes_its_rows() {
    let mut app = app();
    let terminal = draw_app(&mut app);
    assert_eq!(app.message_area.y, 0);
    assert_eq!(app.message_area.height, 18);
    let text = screen(&terminal);
    let logo_y = usize::from((18 - HEIGHT) / 2);
    let logo_x = usize::from((80 - WIDTH) / 2);
    for y in 0..logo_y {
        assert!(text.lines().nth(y).unwrap().trim().is_empty());
    }
    for y in logo_y..logo_y + usize::from(HEIGHT) {
        let line = text.lines().nth(y).unwrap();
        assert!(
            line.chars()
                .skip(logo_x)
                .take(usize::from(WIDTH))
                .any(|cell| cell != ' '),
            "the wordmark must fill row {y}"
        );
        assert!(line.chars().take(logo_x).all(|cell| cell == ' '));
        assert!(
            line.chars()
                .skip(logo_x + usize::from(WIDTH))
                .all(|cell| cell == ' ')
        );
    }
    for y in logo_y + usize::from(HEIGHT)..18 {
        assert!(text.lines().nth(y).unwrap().trim().is_empty());
    }

    app.state.items = vec![message("user", "hello")];
    let text = screen(&draw_app(&mut app));
    assert_eq!(app.message_area.y, 0);
    assert_eq!(app.message_area.height, 18);
    assert!(text.lines().nth(1).unwrap().contains("hello"));
    for line in text.lines().take(18) {
        assert!(
            !line.contains(UPPER) && !line.contains(LOWER),
            "the wordmark must leave the transcript: {line:?}"
        );
    }
}

#[test]
fn a_resumed_conversation_never_shows_the_wordmark() {
    let mut app = app();
    app.state.items = vec![message("user", "earlier question")];
    let terminal = draw_app(&mut app);
    assert_eq!(app.message_area.y, 0);
    assert!(screen(&terminal).contains("earlier question"));
}

#[test]
fn a_local_message_hides_the_wordmark_until_the_next_session() {
    let mut app = app();
    let terminal = draw_app(&mut app);
    let logo_y = usize::from((18 - HEIGHT) / 2);
    assert!(
        screen(&terminal)
            .lines()
            .nth(logo_y)
            .unwrap()
            .contains(UPPER)
    );

    app.record_error("it failed".into());
    let terminal = draw_app(&mut app);
    assert_eq!(app.message_area.y, 0);
    assert!(screen(&terminal).contains("it failed"));
    assert!(
        !screen(&terminal)
            .lines()
            .nth(logo_y)
            .unwrap()
            .contains(UPPER)
    );

    let mut state = app.state.clone();
    state.session_id = "next".into();
    state.items.clear();
    app.update(Update::Applied(Action::Session, state));
    let terminal = draw_app(&mut app);
    assert!(
        screen(&terminal)
            .lines()
            .nth(logo_y)
            .unwrap()
            .contains(UPPER),
        "a new session shows the wordmark again"
    );
}

#[test]
fn the_wordmark_never_clips_itself_or_the_transcript_in_small_terminals() {
    for (width, height, visible) in [
        (1, 1, false),
        (20, 24, false),
        (WIDTH + HORIZONTAL_PADDING * 2 - 1, 24, false),
        (WIDTH + HORIZONTAL_PADDING * 2, 24, true),
        (80, 9, false),
    ] {
        let mut app = app();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| render(frame, &mut app)).unwrap();
        let text = screen(&terminal);
        let has_wordmark = text.contains(UPPER) || text.contains(LOWER);
        assert_eq!(has_wordmark, visible, "{width}x{height}");
    }
}

#[test]
fn wordmark_is_centered_horizontally_and_vertically_between_display_top_and_input_top() {
    let mut app = app();
    for (width, height) in [(80, 24), (100, 30), (81, 25)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| render(frame, &mut app)).unwrap();
        let text = screen(&terminal);
        let layout = super::super::input::InputLayout::new(
            terminal.backend().buffer().area,
            1,
            app.welcome(),
        );
        let display_top = 0;
        let input_top = layout.panel.y;
        let top_height = input_top - display_top;

        let expected_y = display_top + (top_height - HEIGHT) / 2;
        let expected_x = (width - WIDTH) / 2;

        assert_eq!(layout.header.x, expected_x);
        assert_eq!(layout.header.y, expected_y);
        assert_eq!(layout.header.width, WIDTH);
        assert_eq!(layout.header.height, HEIGHT);

        for y in 0..expected_y {
            assert!(
                text.lines().nth(usize::from(y)).unwrap().trim().is_empty(),
                "row {y} must be empty"
            );
        }
        for y in expected_y..expected_y + HEIGHT {
            let line = text.lines().nth(usize::from(y)).unwrap();
            let wordmark_chars: String = line
                .chars()
                .skip(usize::from(expected_x))
                .take(usize::from(WIDTH))
                .collect();
            assert!(
                wordmark_chars.chars().any(|c| c != ' '),
                "row {y} must have wordmark"
            );
            assert!(line.chars().take(usize::from(expected_x)).all(|c| c == ' '));
            assert!(
                line.chars()
                    .skip(usize::from(expected_x + WIDTH))
                    .all(|c| c == ' ')
            );
        }
        for y in expected_y + HEIGHT..input_top {
            assert!(
                text.lines().nth(usize::from(y)).unwrap().trim().is_empty(),
                "row {y} must be empty"
            );
        }
    }
}
