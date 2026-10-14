mod palette;
mod query;
mod recipes;
#[cfg(test)]
mod tests;

use palette::{Palette, adjust};
use ratatui::style::{Color, Style};
pub(super) use recipes::Role;
use recipes::{Base, Recipes};
use std::sync::{LazyLock, RwLock};

static PALETTE: LazyLock<RwLock<Palette>> = LazyLock::new(|| RwLock::new(Palette::default()));
static RECIPES: LazyLock<RwLock<Recipes>> = LazyLock::new(|| RwLock::new(Recipes::default()));

pub(super) fn load_user_theme() -> std::io::Result<()> {
    // Reset first so a failed load never retains a previously loaded theme.
    *RECIPES.write().expect("theme lock poisoned") = Recipes::default();
    let home =
        dirs::home_dir().ok_or_else(|| std::io::Error::other("Cannot determine home directory"))?;
    let recipes = Recipes::load(&home.join(".config/sparrow/theme.json"))?;
    *RECIPES.write().expect("theme lock poisoned") = recipes;
    Ok(())
}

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

fn color(role: Role, foreground: bool, palette: &Palette, recipes: &Recipes) -> Color {
    let item = recipes.recipe(role, foreground);
    let rgb = match item.base {
        Base::Inherit => return color(role.parent(), foreground, palette, recipes),
        // Explicit RGB is a user-selected color, independent of palette guesses.
        Base::Rgb([r, g, b]) => return Color::Rgb(r, g, b),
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

fn style(role: Role, palette: &Palette, recipes: &Recipes) -> Style {
    Style::default()
        .fg(color(role, true, palette, recipes))
        .bg(color(role, false, palette, recipes))
}

fn overlay(role: Role, palette: &Palette, recipes: &Recipes) -> Style {
    let mut style = style(role, palette, recipes);
    if matches!(recipes.recipe(role, true).base, Base::Inherit) {
        style.fg = None;
    }
    if matches!(recipes.recipe(role, false).base, Base::Inherit) {
        style.bg = None;
    }
    style
}

/// Inline fragments keep inherited backgrounds transparent, but honor explicit
/// background overrides without changing the enclosing region.
fn fragment(role: Role, palette: &Palette, recipes: &Recipes) -> Style {
    let mut style = style(role, palette, recipes);
    if matches!(recipes.recipe(role, false).base, Base::Inherit) {
        style.bg = None;
    }
    style
}

pub(super) struct Theme;

impl Theme {
    pub fn style(role: Role) -> Style {
        let palette = PALETTE.read().expect("palette lock poisoned");
        let recipes = RECIPES.read().expect("theme lock poisoned");
        style(role, &palette, &recipes)
    }

    /// Inherited channels must not override the enclosing text region or row.
    pub fn overlay(role: Role) -> Style {
        let palette = PALETTE.read().expect("palette lock poisoned");
        let recipes = RECIPES.read().expect("theme lock poisoned");
        overlay(role, &palette, &recipes)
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
        Self::style(Role::Selected)
    }

    fn fragment(role: Role) -> Style {
        let palette = PALETTE.read().expect("palette lock poisoned");
        let recipes = RECIPES.read().expect("theme lock poisoned");
        fragment(role, &palette, &recipes)
    }

    pub fn muted() -> Style {
        Self::fragment(Role::Context)
    }

    pub fn accent() -> Style {
        Self::fragment(Role::Accent)
    }

    pub fn warning() -> Style {
        Self::fragment(Role::Warning)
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
        Self::fragment(Role::ToolName)
    }

    pub fn tool_command() -> Style {
        Self::fragment(Role::ToolCommand)
    }

    pub fn syntax(token: u8) -> Style {
        Self::fragment(match token {
            1 => Role::Keyword,
            2 => Role::String,
            3 => Role::Function,
            4 => Role::Number,
            5 => Role::Type,
            6 => Role::Comment,
            7 => Role::Constant,
            8 => Role::Variable,
            9 => Role::Property,
            10 => Role::Operator,
            11 => Role::Punctuation,
            12 => Role::Escape,
            13 => Role::Builtin,
            14 => Role::Tag,
            15 => Role::Attribute,
            _ => Role::Code,
        })
    }
}
