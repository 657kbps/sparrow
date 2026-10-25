mod color_math;
mod palette;
mod query;
mod recipes;
#[cfg(test)]
mod tests;
#[cfg(any(windows, test))]
mod windows;
#[cfg(any(windows, test))]
mod windows_osc;

use color_math::{mix, readable};
use palette::Palette;
use ratatui::style::{Color, Modifier, Style};
pub(super) use recipes::Role;
use recipes::{Base, Recipe, Recipes};
use std::{
    collections::HashMap,
    sync::{LazyLock, RwLock},
};

struct CachedStyle {
    full: Style,
    overlay: Style,
    fragment: Style,
}

/// Color correction/quantization belongs on palette changes, not every frame.
#[derive(Default)]
struct ThemeState {
    initialized: bool,
    palette: Palette,
    #[cfg(windows)]
    console: windows::Probe,
    recipes: Recipes,
    styles: HashMap<Role, CachedStyle>,
}

impl ThemeState {
    fn rebuild(&mut self) {
        self.styles = self
            .recipes
            .roles()
            .map(|role| {
                (
                    role,
                    CachedStyle {
                        full: style(role, &self.palette, &self.recipes),
                        overlay: overlay(role, &self.palette, &self.recipes),
                        fragment: fragment(role, &self.palette, &self.recipes),
                    },
                )
            })
            .collect();
    }
}

static STATE: LazyLock<RwLock<ThemeState>> = LazyLock::new(|| {
    let mut state = ThemeState::default();
    state.rebuild();
    RwLock::new(state)
});

pub(super) fn load_user_theme() -> std::io::Result<()> {
    let result = crate::paths::home()
        .map_err(std::io::Error::other)
        .and_then(|home| Recipes::load(&home.join(".config/sparrow/theme.json")));
    let mut state = STATE.write().expect("theme lock poisoned");
    let (recipes, result) = match result {
        Ok(recipes) => (recipes, Ok(())),
        Err(error) => (Recipes::default(), Err(error)),
    };
    state.recipes = recipes;
    state.rebuild();
    result
}

/// Seed fallback colors once per process. Setup and the session UI own separate
/// event streams, but share the terminal palette: a handoff must not discard
/// colors already learned while waiting for a new round of asynchronous replies.
pub(super) fn initialize() -> std::io::Result<()> {
    let mut state = STATE.write().expect("theme lock poisoned");
    if state.initialized {
        drop(state);
        return refresh().map(|_| ());
    }
    state.initialized = true;
    state.palette = Palette::environment();
    #[cfg(windows)]
    let probe_result = {
        state.console = windows::Probe::default();
        let ThemeState {
            palette, console, ..
        } = &mut *state;
        // Own input only here, before EventStream exists. Preserve the native
        // fallback if OSC is unsupported, and replay all non-response input.
        console
            .refresh(palette)
            .and_then(|_| console.startup(palette))
    };
    let mode = state.recipes.mode;
    state.palette.apply_mode(mode);
    state.rebuild();
    drop(state);
    #[cfg(windows)]
    {
        probe_result
    }
    #[cfg(not(windows))]
    {
        refresh().map(|_| ())
    }
}

/// Re-query on focus/resume without discarding the last usable palette.
pub(super) fn refresh() -> std::io::Result<bool> {
    #[cfg(windows)]
    {
        let mut state = STATE.write().expect("theme lock poisoned");
        let ThemeState {
            palette, console, ..
        } = &mut *state;
        let changed = console.refresh(palette)?;
        if changed {
            state.rebuild();
        }
        Ok(changed)
    }
    #[cfg(unix)]
    query::send(
        &mut std::io::stdout().lock(),
        std::env::var_os("TMUX").is_some(),
    )?;
    #[cfg(not(windows))]
    Ok(false)
}

#[derive(Default)]
pub(super) struct ColorProbe(query::Probe);

impl ColorProbe {
    pub fn refresh(&mut self) -> std::io::Result<bool> {
        self.0 = query::Probe::default();
        refresh()
    }

    /// Apply late replies as well as immediate ones. Invalidate rendered text
    /// when this returns true; terminal colors are not keyboard input.
    pub fn apply(&mut self, body: &str) -> bool {
        let mut state = STATE.write().expect("theme lock poisoned");
        let changed = self.0.apply(body, &mut state.palette);
        if changed {
            state.rebuild();
        }
        changed
    }
}

fn inherited_recipe(mut role: Role, foreground: bool, recipes: &Recipes) -> Recipe {
    loop {
        let recipe = recipes.recipe(role, foreground);
        if recipe.base != Base::Inherit {
            return recipe;
        }
        role = role.parent();
    }
}

fn base_color(base: Base, foreground: bool, palette: &Palette) -> Color {
    match base {
        Base::Rgb([r, g, b]) => Color::Rgb(r, g, b),
        Base::Foreground if foreground => Color::Reset,
        Base::Background if !foreground => Color::Reset,
        Base::Foreground if palette.foreground_known => palette.output(palette.foreground, None),
        Base::Background if palette.background_known => palette.output(palette.background, None),
        Base::Ansi(index) if usize::from(index) < palette.limit => Color::Indexed(index),
        Base::Ansi(index) => palette.output(palette.colors[usize::from(index)], None),
        _ => Color::Reset,
    }
}

fn background(role: Role, palette: &Palette, recipes: &Recipes) -> Color {
    let recipe = inherited_recipe(role, false, recipes);
    let base = base_color(recipe.base, false, palette);
    if recipe.mix == 0.0 || matches!(recipe.base, Base::Rgb(_)) {
        return base;
    }
    // Do not paint panels from guessed terminal colors or coarse ANSI slots.
    if palette.limit <= 16 || !palette.foreground_known {
        return Color::Reset;
    }
    palette.rgb(base, false).map_or(Color::Reset, |rgb| {
        palette.output(mix(rgb, palette.foreground, recipe.mix), None)
    })
}

fn foreground(role: Role, bg: Color, palette: &Palette, recipes: &Recipes) -> Color {
    let recipe = inherited_recipe(role, true, recipes);
    let base = base_color(recipe.base, true, palette);
    // Explicit hex colors are never silently mixed or contrast-corrected.
    if matches!(recipe.base, Base::Rgb(_)) {
        return base;
    }
    let (Some(original), Some(bg)) = (palette.rgb(base, true), palette.rgb(bg, false)) else {
        return base;
    };
    let rgb = mix(original, bg, recipe.mix);
    let rgb = readable(rgb, bg, recipe.contrast);
    if rgb == original {
        return base;
    }
    palette.output(rgb, Some((bg, recipe.contrast)))
}

fn selection_fallback(role: Role, palette: &Palette, recipes: &Recipes) -> bool {
    let selection =
        matches!(role, Role::Selected | Role::InputSelection) || role.parent() == Role::Selected;
    let recipe = inherited_recipe(role, false, recipes);
    selection
        && !matches!(inherited_recipe(role, true, recipes).base, Base::Rgb(_))
        && recipe.base == Base::Background
        && recipe.mix > 0.0
        && (palette.limit <= 16 || !palette.foreground_known || !palette.background_known)
}

fn style(role: Role, palette: &Palette, recipes: &Recipes) -> Style {
    let bg = background(role, palette, recipes);
    if selection_fallback(role, palette, recipes) {
        return Style::default()
            .fg(Color::Reset)
            .bg(Color::Reset)
            .add_modifier(Modifier::REVERSED);
    }
    Style::default()
        .fg(foreground(role, bg, palette, recipes))
        .bg(bg)
}

#[cfg(test)]
fn color(role: Role, foreground: bool, palette: &Palette, recipes: &Recipes) -> Color {
    let style = style(role, palette, recipes);
    if foreground {
        style.fg.unwrap()
    } else {
        style.bg.unwrap()
    }
}

fn overlay(role: Role, palette: &Palette, recipes: &Recipes) -> Style {
    let mut style = style(role, palette, recipes);
    if matches!(recipes.recipe(role, true).base, Base::Inherit)
        && style.fg == self::style(role.parent(), palette, recipes).fg
    {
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

fn on(role: Role, region: Role, palette: &Palette, recipes: &Recipes) -> Style {
    if matches!(recipes.recipe(role, false).base, Base::Inherit) {
        Style::default().fg(foreground(
            role,
            background(region, palette, recipes),
            palette,
            recipes,
        ))
    } else {
        fragment(role, palette, recipes)
    }
}

pub(super) struct Theme;

impl Theme {
    pub fn style(role: Role) -> Style {
        STATE.read().expect("theme lock poisoned").styles[&role].full
    }

    /// Inherited channels must not override the enclosing text region or row.
    pub fn overlay(role: Role) -> Style {
        STATE.read().expect("theme lock poisoned").styles[&role].overlay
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

    /// Highlighted row in pickers; reverse terminal defaults if probing is unavailable.
    pub fn selected() -> Style {
        Self::style(Role::Selected)
    }

    fn fragment(role: Role) -> Style {
        STATE.read().expect("theme lock poisoned").styles[&role].fragment
    }

    /// Inline semantic color on a particular region, without repainting its background.
    pub fn on(role: Role, region: Role) -> Style {
        let state = STATE.read().expect("theme lock poisoned");
        on(role, region, &state.palette, &state.recipes)
    }

    pub fn muted() -> Style {
        Self::fragment(Role::Context)
    }

    pub fn warning() -> Style {
        Self::fragment(Role::Warning)
    }

    pub fn error() -> Style {
        Self::style(Role::Notice)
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
