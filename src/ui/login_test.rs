use super::*;
use crate::ui::{Update, render, render_test::app};
use crossterm::event::Event;
use ratatui::{Terminal, backend::TestBackend};
fn press(app: &mut App, commands: &mpsc::Sender<Command>, code: KeyCode) {
    app.handle(
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE)),
        commands,
    );
}
#[test]
fn login_uses_device_code_and_never_accepts_pasted_credentials() {
    let mut app = app();
    let (commands, mut received) = mpsc::channel(8);
    open(&mut app);
    press(&mut app, &commands, KeyCode::Enter);
    assert!(matches!(
        received.try_recv().unwrap(),
        Command::Login {
            method: LoginMethod::DeviceCode,
            ..
        }
    ));
    let id = app.login.as_ref().unwrap().id;
    app.update(Update::Login(
        id,
        LoginEvent::DeviceCode {
            url: "https://auth.openai.com/codex/device".into(),
            code: "ABCD-EFGH".into(),
        },
    ));
    app.handle(Event::Paste("private-token".into()), &commands);
    assert!(app.editor.expanded_text().is_empty());
    assert!(app.state.items.is_empty());
    press(&mut app, &commands, KeyCode::Char('c'));
    assert_eq!(app.clipboard.as_deref(), Some("ABCD-EFGH"));
    press(&mut app, &commands, KeyCode::Esc);
    assert!(matches!(
        received.try_recv().unwrap(),
        Command::CancelLogin(_)
    ));
    app.update(Update::Login(id, LoginEvent::Complete));
    assert!(app.login.is_none());
    open(&mut app);
    app.login.as_mut().unwrap().phase = Phase::Starting;
    app.update(Update::Login(id, LoginEvent::Complete));
    assert!(matches!(app.login.as_ref().unwrap().phase, Phase::Starting));
}
#[test]
fn device_login_renders_at_narrow_sizes() {
    let mut app = app();
    open(&mut app);
    app.login.as_mut().unwrap().phase = Phase::Starting;
    update(
        &mut app,
        LoginEvent::DeviceCode {
            url: format!("https://auth.openai.com/{}", "a".repeat(500)),
            code: "code".into(),
        },
    );
    for (width, height) in [(1, 1), (20, 8), (80, 24)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
    }
}
