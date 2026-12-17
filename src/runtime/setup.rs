//! Two interactive steps: provider settings, then model selection or manual completion.
use super::{
    setup_config,
    setup_presets::{self, Preset},
};
use crate::{
    core::{config::Provider, provider_registry},
    ui::setup::{self, Events, Row},
};
use anyhow::{Context, Result, ensure};
use crossterm::{
    event::{
        DisableFocusChange, DisableMouseCapture, EnableBracketedPaste, EnableFocusChange,
        EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{backend::CrosstermBackend, widgets::ListState};
use std::{
    io::{IsTerminal, Stdout},
    path::{Path, PathBuf},
};

type Terminal = ratatui::Terminal<CrosstermBackend<Stdout>>;

pub(super) enum Outcome {
    Cancelled,
    Ready,
    Manual { path: PathBuf, provider: String },
}

struct Guard {
    raw: bool,
    screen: bool,
}
impl Drop for Guard {
    fn drop(&mut self) {
        if self.screen {
            let _ = crate::ui::disable_bracketed_paste(&mut std::io::stdout());
            let _ = execute!(
                std::io::stdout(),
                DisableFocusChange,
                DisableMouseCapture,
                LeaveAlternateScreen,
                crossterm::cursor::Show
            );
        }
        if self.raw {
            let _ = disable_raw_mode();
        }
    }
}

enum Action {
    Edit,
    Paste,
    Choose,
    Discover,
}

struct Form {
    rig_provider: String,
    name: String,
    url: String,
    api: String,
    key: String,
    key_env: String,
    field: usize,
}
impl Form {
    fn from_preset(preset: &Preset) -> Self {
        let key = if std::env::var(&preset.key_env).is_ok_and(|value| !value.trim().is_empty()) {
            format!("${}", preset.key_env)
        } else {
            String::new()
        };
        let field = if preset.name.is_empty() {
            0
        } else if preset.base_url.is_empty() {
            1
        } else {
            3
        };
        Self {
            rig_provider: preset.rig_provider.clone(),
            name: preset.name.clone(),
            url: preset.base_url.clone(),
            api: preset.api.clone(),
            key,
            key_env: preset.key_env.clone(),
            field,
        }
    }
    fn provider(&self) -> Result<Provider> {
        // Reuse URL/name/key validation, then bind the explicitly selected dialect.
        let mut provider =
            setup_config::provider(&self.name, &self.url, "openai-completions", &self.key)?;
        provider.rig_provider = Some(self.rig_provider.clone());
        provider.api.clone_from(&self.api);
        provider_registry::validate(provider.rig_provider.as_deref(), &provider.api)?;
        Ok(provider)
    }
    fn text(&mut self) -> Option<&mut String> {
        match self.field {
            0 => Some(&mut self.name),
            1 => Some(&mut self.url),
            3 => Some(&mut self.key),
            _ => None,
        }
    }
    fn key(&mut self, key: KeyEvent) -> Action {
        match key.code {
            KeyCode::Char('p') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                return Action::Choose;
            }
            KeyCode::Tab | KeyCode::Down => self.field = (self.field + 1) % 4,
            KeyCode::BackTab | KeyCode::Up => self.field = (self.field + 3) % 4,
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') if self.field == 2 => {
                if provider_registry::validate(Some(&self.rig_provider), "openai-responses").is_ok()
                {
                    self.api = if self.api == "openai-completions" {
                        "openai-responses"
                    } else {
                        "openai-completions"
                    }
                    .into();
                }
            }
            KeyCode::Enter if self.field == 3 => return Action::Discover,
            KeyCode::Enter => self.field += 1,
            KeyCode::Backspace => {
                if let Some(text) = self.text() {
                    text.pop();
                }
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(text) = self.text() {
                    text.clear();
                }
            }
            KeyCode::Char('v') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if self.text().is_some() {
                    return Action::Paste;
                }
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.paste(&c.to_string())
            }
            _ => {}
        }
        Action::Edit
    }
    fn paste(&mut self, value: &str) {
        if let Some(text) = self.text() {
            for c in value.chars().filter(|c| !c.is_control()) {
                if text.len() + c.len_utf8() > 4096 {
                    break;
                }
                text.push(c);
            }
        }
    }
    fn items(&self) -> Vec<Row> {
        let key = if let Some(name) = self.key.strip_prefix('$') {
            format!(
                "(from {})",
                name.trim_start_matches('{').trim_end_matches('}')
            )
        } else if self.key.is_empty() {
            format!("(optional; enter key or ${})", self.key_env)
        } else {
            "*".repeat(self.key.chars().count().min(24))
        };
        vec![
            Row::new(
                format!("Provider name: {}", self.name),
                !self.name.is_empty(),
            ),
            Row::new(format!("Base URL: {}", self.url), !self.url.is_empty()),
            Row::new(format!("API type: {}", self.api), true),
            Row::new(format!("API key: {key}"), !self.key.is_empty()),
        ]
    }
}

fn cancelled(event: &Event) -> bool {
    matches!(event, Event::Key(key) if key.kind != KeyEventKind::Release &&
        (key.code == KeyCode::Esc || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL))))
}
fn draw(
    terminal: &mut Terminal,
    title: &str,
    items: Vec<Row>,
    state: &mut ListState,
    help: &str,
    error: &str,
) -> Result<()> {
    terminal.draw(|frame| setup::render(frame, title, &items, state, help, error))?;
    Ok(())
}
fn page_size(terminal: &Terminal) -> Result<usize> {
    Ok(usize::from(terminal.size()?.height.saturating_sub(8)).max(1))
}
fn move_selection(input: &Event, selected: &mut usize, len: usize, page: usize) {
    match input {
        Event::Key(key) if key.kind != KeyEventKind::Release => {
            setup_presets::navigate(key.code, selected, len, page)
        }
        Event::Mouse(mouse) if mouse.kind == MouseEventKind::ScrollUp => {
            setup_presets::navigate(KeyCode::PageUp, selected, len, 3)
        }
        Event::Mouse(mouse) if mouse.kind == MouseEventKind::ScrollDown => {
            setup_presets::navigate(KeyCode::PageDown, selected, len, 3)
        }
        _ => {}
    }
}

enum Choice {
    Cancelled,
    Back,
    Selected(usize),
}
async fn choose_provider(
    terminal: &mut Terminal,
    events: &mut Events,
    presets: &[Preset],
    selected: &mut usize,
    back: bool,
) -> Result<Choice> {
    let mut state = ListState::default();
    loop {
        state.select(Some(*selected));
        let help = if back {
            "↑↓ / wheel: move · PgUp/PgDn: page · Home/End: jump · Enter: choose · B: back"
        } else {
            "↑↓ / wheel: move · PgUp/PgDn: page · Home/End: jump · Enter: choose"
        };
        draw(
            terminal,
            "1/2 · Choose a provider",
            presets.iter().map(|p| Row::new(&p.label, true)).collect(),
            &mut state,
            help,
            "",
        )?;
        let Some(input) = events.next().await? else {
            continue;
        };
        if cancelled(&input) {
            return Ok(Choice::Cancelled);
        }
        move_selection(&input, selected, presets.len(), page_size(terminal)?);
        if let Event::Key(key) = input {
            if key.kind == KeyEventKind::Release {
                continue;
            }
            match key.code {
                KeyCode::Char('b' | 'B') if back => return Ok(Choice::Back),
                KeyCode::Enter => return Ok(Choice::Selected(*selected)),
                _ => {}
            }
        }
    }
}

async fn manual_models(
    terminal: &mut Terminal,
    events: &mut Events,
    home: &Path,
    name: &str,
    provider: &Provider,
    error: &str,
) -> Result<Option<Outcome>> {
    let quoted = serde_json::to_string(name)?;
    let rows = || {
        vec![
            Row::new("No usable models were discovered.", true),
            Row::new("Save provider settings, then open:", true),
            Row::new("~/.config/sparrow/models.json", true),
            Row::new(
                format!("Complete providers[{quoted}].models and restart Sparrow."),
                true,
            ),
            Row::new(
                "Model fields: id, name, reasoning, contextWindow, maxTokens.",
                false,
            ),
        ]
    };
    loop {
        draw(
            terminal,
            "2/2 · Complete models manually",
            rows(),
            &mut ListState::default(),
            "Enter: save provider / exit · B: edit provider / retry",
            error,
        )?;
        let Some(input) = events.next().await? else {
            continue;
        };
        if cancelled(&input) {
            return Ok(Some(Outcome::Cancelled));
        }
        if let Event::Key(key) = input {
            if key.kind == KeyEventKind::Release {
                continue;
            }
            match key.code {
                KeyCode::Char('b' | 'B') => return Ok(None),
                KeyCode::Enter => {
                    setup_config::save_manual(home, name, provider.clone())
                        .await
                        .context("Cannot save provider for manual completion")?;
                    return Ok(Some(Outcome::Manual {
                        path: home.join(".config/sparrow/models.json"),
                        provider: name.into(),
                    }));
                }
                _ => {}
            }
        }
    }
}

pub(super) async fn run(home: &Path) -> Result<Outcome> {
    ensure!(
        std::io::stdin().is_terminal() && std::io::stdout().is_terminal(),
        "First-run setup needs an interactive terminal. Run sparrow in a terminal to configure a provider, or create ~/.config/sparrow/models.json manually"
    );
    let mut guard = Guard {
        raw: false,
        screen: false,
    };
    enable_raw_mode()?;
    guard.raw = true;
    guard.screen = true;
    execute!(
        std::io::stdout(),
        EnterAlternateScreen,
        EnableBracketedPaste,
        EnableFocusChange,
        EnableMouseCapture
    )?;
    let mut terminal = Terminal::new(CrosstermBackend::new(std::io::stdout()))?;
    terminal.hide_cursor()?;
    let mut events = Events::new();
    let presets = setup_presets::all();
    let mut chosen = 0;
    let index =
        match choose_provider(&mut terminal, &mut events, &presets, &mut chosen, false).await? {
            Choice::Selected(index) => index,
            _ => return Ok(Outcome::Cancelled),
        };
    let mut form = Form::from_preset(&presets[index]);
    let mut state = ListState::default();
    let mut error = String::new();
    'form: loop {
        state.select(Some(form.field));
        draw(
            &mut terminal,
            "1/2 · Configure your provider",
            form.items(),
            &mut state,
            "Tab / ↑↓: field · Enter: next / discover · ←/→: API type · Ctrl+P: provider · Ctrl+U: clear",
            &error,
        )?;
        let input = events.next().await?;
        if input.as_ref().is_some_and(cancelled) {
            return Ok(Outcome::Cancelled);
        }
        let action = match input {
            Some(Event::Paste(text)) => {
                form.paste(&text);
                Action::Edit
            }
            Some(Event::Key(key)) if key.kind != KeyEventKind::Release => form.key(key),
            _ => Action::Edit,
        };
        match action {
            Action::Edit => continue,
            Action::Paste => {
                match crate::ui::read_clipboard().await {
                    Ok(crate::ui::ClipboardPaste::Text(text)) => {
                        form.paste(&text);
                        error.clear();
                    }
                    Ok(crate::ui::ClipboardPaste::Image(_)) => {
                        error = "Images cannot be pasted here".into();
                    }
                    Ok(crate::ui::ClipboardPaste::UnsupportedImage) => {
                        error = "Unsupported image format".into();
                    }
                    Err(problem) => error = format!("Cannot paste clipboard: {problem:#}"),
                }
                continue;
            }
            Action::Choose => {
                match choose_provider(&mut terminal, &mut events, &presets, &mut chosen, true)
                    .await?
                {
                    Choice::Selected(index) => {
                        form = Form::from_preset(&presets[index]);
                        error.clear();
                    }
                    Choice::Cancelled => return Ok(Outcome::Cancelled),
                    Choice::Back => {}
                }
                continue;
            }
            Action::Discover => {}
        }
        let mut provider = match form.provider() {
            Ok(provider) => provider,
            Err(problem) => {
                error = problem.to_string();
                continue;
            }
        };
        error.clear();
        let models = {
            let discovery = setup_config::discover(&provider);
            tokio::pin!(discovery);
            loop {
                draw(
                    &mut terminal,
                    "Discovering models…",
                    vec![Row::new("Connecting to the provider…", false)],
                    &mut ListState::default(),
                    "",
                    "",
                )?;
                tokio::select! {
                    result = &mut discovery => break result,
                    input = events.next() => { if input?.as_ref().is_some_and(cancelled) { return Ok(Outcome::Cancelled); } }
                }
            }
        };
        provider.models = match models {
            Ok(models) => models,
            Err(problem) => {
                if let Some(outcome) = manual_models(
                    &mut terminal,
                    &mut events,
                    home,
                    &form.name,
                    &provider,
                    &problem.to_string(),
                )
                .await?
                {
                    return Ok(outcome);
                }
                continue;
            }
        };
        let mut enabled = vec![true; provider.models.len()];
        let mut selected = 0;
        let mut selection_state = ListState::default();
        error.clear();
        loop {
            selection_state.select(Some(selected));
            let rows = provider
                .models
                .iter()
                .zip(&enabled)
                .map(|(model, on)| {
                    Row::new(
                        format!("[{}] {}", if *on { 'x' } else { ' ' }, model.id),
                        *on,
                    )
                })
                .collect();
            let count = enabled.iter().filter(|on| **on).count();
            draw(
                &mut terminal,
                &format!("2/2 · Enable models ({count}/{})", enabled.len()),
                rows,
                &mut selection_state,
                "↑↓ / wheel: move · PgUp/PgDn: page · Home/End: jump · Space: toggle · A: all / none · B: back · Enter: save / new session",
                &error,
            )?;
            let Some(input) = events.next().await? else {
                continue;
            };
            if cancelled(&input) {
                return Ok(Outcome::Cancelled);
            }
            move_selection(&input, &mut selected, enabled.len(), page_size(&terminal)?);
            let Event::Key(key) = input else {
                continue;
            };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            match key.code {
                KeyCode::Char(' ') => enabled[selected] = !enabled[selected],
                KeyCode::Char('a' | 'A') => {
                    let all = enabled.iter().all(|on| *on);
                    enabled.fill(!all);
                }
                KeyCode::Char('b' | 'B') => {
                    error.clear();
                    continue 'form;
                }
                KeyCode::Enter => {
                    if count == 0 {
                        error = "Select at least one model before continuing.".into();
                        continue;
                    }
                    let (config, models) =
                        setup_config::documents(&form.name, provider.clone(), &enabled)?;
                    setup_config::save(home, &config, &models)
                        .await
                        .context("Cannot save initial configuration")?;
                    return Ok(Outcome::Ready);
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn custom_form_navigation_and_secret_masking() {
        let mut form = Form::from_preset(&setup_presets::all()[0]);
        form.key.clear();
        form.paste("example\n");
        assert_eq!(form.name, "example");
        assert!(matches!(form.key(KeyCode::Enter.into()), Action::Edit));
        form.paste("https://example.com/v1");
        form.key(KeyCode::Tab.into());
        form.key(KeyCode::Right.into());
        assert_eq!(form.api, "openai-responses");
        form.key(KeyCode::Enter.into());
        form.paste("secret");
        assert!(form.items().iter().all(|row| !row.text.contains("secret")));
        assert!(matches!(form.key(KeyCode::Enter.into()), Action::Discover));
        assert!(matches!(
            form.key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL)),
            Action::Paste
        ));
        form.field = 2;
        assert!(matches!(
            form.key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL)),
            Action::Edit
        ));
        form.field = 3;
        form.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert!(form.key.is_empty());
    }
    #[test]
    fn preset_populates_dialect_endpoint_api_and_specific_environment_hint() {
        let presets = setup_presets::all();
        let preset = presets
            .iter()
            .find(|preset| preset.name == "deepseek")
            .unwrap();
        let mut form = Form::from_preset(preset);
        form.key.clear();
        assert_eq!(
            form.provider().unwrap().rig_provider.as_deref(),
            Some("deepseek")
        );
        assert_eq!(form.url, "https://api.deepseek.com");
        assert_eq!(form.api, "openai-completions");
        assert_eq!(form.items().len(), 4);
        assert!(
            form.items()
                .iter()
                .all(|row| !row.text.contains("Rig provider"))
        );
        assert!(form.items()[3].text.contains("DEEPSEEK_API_KEY"));
        form.key = "$DEEPSEEK_API_KEY".into();
        assert!(form.items()[3].text.contains("from DEEPSEEK_API_KEY"));
        assert!(form.items()[3].configured);
        form.key = "literal-secret".into();
        assert!(!form.items()[3].text.contains("literal-secret"));
        form.field = 3;
        form.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert!(form.provider().unwrap().api_key.is_none());
    }
    #[test]
    fn four_visible_fields_wrap_and_provider_picker_has_a_shortcut() {
        let mut form = Form::from_preset(&setup_presets::all()[0]);
        assert_eq!(form.field, 0);
        form.key(KeyCode::BackTab.into());
        assert_eq!(form.field, 3);
        form.key(KeyCode::Tab.into());
        assert_eq!(form.field, 0);
        for expected in [1, 2, 3, 0] {
            form.key(KeyCode::Down.into());
            assert_eq!(form.field, expected);
        }
        for field in 0..4 {
            form.field = field;
            assert!(matches!(
                form.key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL)),
                Action::Choose
            ));
            assert_eq!(form.field, field);
        }
    }
    #[test]
    fn escape_and_ctrl_c_cancel_but_release_does_not() {
        assert!(cancelled(&Event::Key(KeyCode::Esc.into())));
        assert!(cancelled(&Event::Key(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL
        ))));
        let mut key = KeyEvent::from(KeyCode::Esc);
        key.kind = KeyEventKind::Release;
        assert!(!cancelled(&Event::Key(key)));
    }
}
