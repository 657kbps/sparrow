use super::{render_test::app, terminal::draw_frame};
use ratatui::{
    Terminal,
    backend::{Backend, ClearType, TestBackend, WindowSize},
    buffer::Cell,
    layout::{Position, Size},
};
use std::convert::Infallible;

struct CursorBackend {
    inner: TestBackend,
    events: Vec<&'static str>,
    visible_during_draw: bool,
}
impl Backend for CursorBackend {
    type Error = Infallible;
    fn draw<'a, I>(&mut self, content: I) -> Result<(), Self::Error>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        self.visible_during_draw |= self.inner.cursor_visible();
        self.events.push("draw");
        self.inner.draw(content)
    }
    fn hide_cursor(&mut self) -> Result<(), Self::Error> {
        self.events.push("hide");
        self.inner.hide_cursor()
    }
    fn show_cursor(&mut self) -> Result<(), Self::Error> {
        self.events.push("show");
        self.inner.show_cursor()
    }
    fn get_cursor_position(&mut self) -> Result<Position, Self::Error> {
        self.inner.get_cursor_position()
    }
    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> Result<(), Self::Error> {
        self.events.push("position");
        self.inner.set_cursor_position(position)
    }
    fn clear(&mut self) -> Result<(), Self::Error> {
        self.inner.clear()
    }
    fn clear_region(&mut self, kind: ClearType) -> Result<(), Self::Error> {
        self.inner.clear_region(kind)
    }
    fn size(&self) -> Result<Size, Self::Error> {
        self.inner.size()
    }
    fn window_size(&mut self) -> Result<WindowSize, Self::Error> {
        self.inner.window_size()
    }
    fn flush(&mut self) -> Result<(), Self::Error> {
        self.inner.flush()
    }
}
#[test]
fn long_streaming_diffs_never_render_with_a_visible_hardware_cursor() {
    let mut app = app();
    app.state.items = vec![
        serde_json::from_value(
            serde_json::json!({"kind":"assistant","text":"long output\n".repeat(300)}),
        )
        .unwrap(),
    ];
    let backend = CursorBackend {
        inner: TestBackend::new(80, 24),
        events: vec![],
        visible_during_draw: false,
    };
    let mut terminal = Terminal::new(backend).unwrap();
    for _ in 0..10 {
        terminal.backend_mut().events.clear();
        app.state.items[0].text.push_str("stream update\n");
        draw_frame(&mut terminal, &mut app).unwrap();
        let backend = terminal.backend();
        assert!(!backend.visible_during_draw);
        assert_eq!(backend.events.first(), Some(&"hide"));
        assert!(backend.events.ends_with(&["position", "show"]));
        assert!(backend.inner.cursor_visible());
        terminal.backend_mut().inner.assert_cursor_position((2, 19));
    }
    app.screen = super::Screen::Sessions {
        entries: vec![],
        selected: 0,
        loading: false,
        scroll: 0,
        rows: 0,
    };
    draw_frame(&mut terminal, &mut app).unwrap();
    assert!(!terminal.backend().inner.cursor_visible());
    terminal
        .backend_mut()
        .inner
        .assert_cursor_position(Position::ORIGIN);
}

#[test]
fn no_text_focus_hides_and_parks_the_hardware_cursor() {
    use super::{Update, rewind};
    let mut app = app();
    let backend = CursorBackend {
        inner: TestBackend::new(80, 24),
        events: vec![],
        visible_during_draw: false,
    };
    let mut terminal = Terminal::new(backend).unwrap();
    draw_frame(&mut terminal, &mut app).unwrap();
    // The editor owns text input, so the caret is drawn where the draft is.
    assert!(terminal.backend().inner.cursor_visible());
    terminal.backend_mut().inner.assert_cursor_position((2, 19));
    // The activity menu takes every key: nothing on screen accepts text, so the
    // cursor is hidden and parked instead of waiting on the input line, where a
    // terminal composes input-method text and shows its candidate window.
    app.queue.expanded = true;
    draw_frame(&mut terminal, &mut app).unwrap();
    assert!(!terminal.backend().inner.cursor_visible());
    terminal
        .backend_mut()
        .inner
        .assert_cursor_position(Position::ORIGIN);
    app.queue.expanded = false;
    // The rewind picker is a list as well, and it owns the keys while it is open.
    let mut state = app.state.clone();
    state.items = vec![
        serde_json::from_value(serde_json::json!({"kind":"user","text":"first message"})).unwrap(),
    ];
    app.update(Update::State(state));
    assert!(rewind::open(&mut app), "the rewind picker did not open");
    draw_frame(&mut terminal, &mut app).unwrap();
    assert!(!terminal.backend().inner.cursor_visible());
    terminal
        .backend_mut()
        .inner
        .assert_cursor_position(Position::ORIGIN);
}
