mod palette;
mod query;
mod recipes;
#[cfg(test)]
mod tests;

use palette::{Palette, adjust};
use ratatui::style::{Color, Style};
use recipes::Base;
pub(super) use recipes::Role;
use std::sync::{LazyLock, RwLock};

static PALETTE: LazyLock<RwLock<Palette>> = LazyLock::new(|| RwLock::new(Palette::default()));

pub(super) fn initialize() -> std::io::Result<()> {
    *PALETTE.write().expect("palette lock poisoned") = Palette::environment();
    #[cfg(unix)]
    query::send(
        &mut std::io::stdout().lock(),
        std::env::var_os("TMUX").is_some(),
    )?;
    Ok(())
}

#[derive(Default)]
pub(super) struct ColorProbe(query::Probe);

impl ColorProbe {
    /// Apply late replies as well as immediate ones. Invalidate rendered text
    /// when this returns true; terminal colors are not keyboard input.
    pub fn apply(&mut self, body: &str) -> bool {
        self.0
            .apply(body, &mut PALETTE.write().expect("palette lock poisoned"))
    }
}

fn color(role: Role, foreground: bool, palette: &Palette) -> Color {
    let item = role.recipe(foreground);
    let rgb = match item.base {
        Base::Inherit => return color(role.parent(), foreground, palette),
        Base::Foreground if foreground && item.lightness == 0.0 => return Color::Reset,
        Base::Background if !foreground && (item.lightness == 0.0 || palette.limit <= 16) => {
            // With only ANSI colors available, an adjusted background cannot
            // be approximated reliably from guessed/customized palette slots.
            // Keep the terminal background rather than painting a tinted panel.
            return Color::Reset;
        }
        Base::Ansi(index) if item.lightness == 0.0 && usize::from(index) < palette.limit => {
            return Color::Indexed(index);
        }
        Base::Foreground => palette.foreground,
        Base::Background => palette.background,
        Base::Ansi(index) => palette.colors[usize::from(index)],
    };
    palette.output(adjust(rgb, item.lightness))
}
pub(super) struct Theme;

impl Theme {
    pub fn style(role: Role) -> Style {
        let palette = PALETTE.read().expect("palette lock poisoned");
        Style::default()
            .fg(color(role, true, &palette))
            .bg(color(role, false, &palette))
    }

    /// Inherited channels must not override the enclosing Markdown region.
    pub fn overlay(role: Role) -> Style {
        let mut style = Self::style(role);
        if matches!(role.recipe(true).base, Base::Inherit) {
            style.fg = None;
        }
        if matches!(role.recipe(false).base, Base::Inherit) {
            style.bg = None;
        }
        style
    }

    pub fn text() -> Style {
        Self::style(Role::Surface)
    }

    pub fn user() -> Style {
        Self::style(Role::User)
    }

    pub fn panel() -> Style {
        Self::style(Role::Input)
    }

    /// Highlighted row in pickers: bright background with dark inverted text.
    pub fn selected() -> Style {
        Style::default()
            .bg(Color::Rgb(224, 224, 224))
            .fg(Color::Rgb(32, 32, 32))
    }

    pub fn muted() -> Style {
        Style::default().fg(Self::style(Role::Context).fg.unwrap_or(Color::Reset))
    }

    pub fn accent() -> Style {
        Style::default().fg(Color::Indexed(4))
    }

    pub fn warning() -> Style {
        Style::default().fg(Color::Rgb(255, 165, 0))
    }

    pub fn error() -> Style {
        Self::style(Role::Notice)
    }

    pub fn thinking() -> Style {
        Self::style(Role::Thinking)
    }

    pub fn tool() -> Style {
        Self::style(Role::Tool)
    }

    pub fn tool_name() -> Style {
        Style::default().fg(Self::style(Role::ToolName).fg.unwrap_or(Color::Reset))
    }

    pub fn tool_command() -> Style {
        Style::default().fg(Self::style(Role::ToolCommand).fg.unwrap_or(Color::Reset))
    }

    pub fn syntax(token: u8) -> Style {
        Self::style(match token {
            1 => Role::Keyword,
            2 => Role::String,
            3 => Role::Function,
            4 => Role::Number,
            5 => Role::Type,
            6 => Role::Comment,
            _ => Role::Code,
        })
    }
}
