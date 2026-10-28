use super::*;
use color_math::{contrast, mix};
use recipes::Mode;
use std::io::ErrorKind;

fn merged(overrides: &str) -> Recipes {
    Recipes::merged(overrides).unwrap_or_else(|error| panic!("theme must parse: {error}"))
}

fn palette(foreground: [u8; 3], background: [u8; 3], truecolor: bool, limit: usize) -> Palette {
    Palette {
        foreground,
        background,
        foreground_known: true,
        background_known: true,
        ansi_known: true,
        truecolor,
        limit,
        ..Palette::default()
    }
}

fn roles() -> Vec<Role> {
    let export: serde_json::Value = serde_json::from_str(include_str!("colors.json")).unwrap();
    export["colors"]
        .as_object()
        .unwrap()
        .keys()
        .map(|key| serde_json::from_value(serde_json::json!(key)).unwrap())
        .collect()
}

fn assert_readable(role: Role, palette: &Palette, recipes: &Recipes) {
    let style = style(role, palette, recipes);
    assert!(!style.add_modifier.contains(Modifier::REVERSED));
    let fg = palette.rgb(style.fg.unwrap(), true).unwrap();
    let bg = palette.rgb(style.bg.unwrap(), false).unwrap();
    let minimum = inherited_recipe(role, true, recipes).contrast;
    assert!(
        contrast(fg, bg) >= minimum,
        "{role:?}: {fg:?} on {bg:?}, ratio {} < {minimum}",
        contrast(fg, bg)
    );
}

#[cfg(windows)]
#[test]
fn user_theme_follows_the_explicit_windows_profile() {
    const MARKER: &str = "SPARROW_THEME_PROFILE_TEST";
    if std::env::var_os(MARKER).is_some() {
        load_user_theme().unwrap();
        assert_eq!(
            STATE
                .read()
                .unwrap()
                .recipes
                .recipe(Role::Input, false)
                .base,
            Base::Rgb([18, 52, 86])
        );
        return;
    }
    // Isolate both the environment and global theme state from parallel tests.
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join(".config/sparrow");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("theme.json"),
        r##"{"colors":{"input":{"background":"#123456"}}}"##,
    )
    .unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "ui::theme::tests::user_theme_follows_the_explicit_windows_profile",
            "--nocapture",
        ])
        .env("USERPROFILE", home.path())
        .env(MARKER, "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn reinitialization_preserves_probed_palette_until_fresh_replies_arrive() {
    const MARKER: &str = "SPARROW_THEME_HANDOFF_TEST";
    if std::env::var_os(MARKER).is_some() {
        load_user_theme().unwrap();
        initialize().unwrap();
        let mut setup_probe = ColorProbe::default();
        assert!(setup_probe.apply("10;#223344"));
        assert!(setup_probe.apply("11;#ddeeff"));
        for index in 0..16 {
            setup_probe.apply(&format!("4;{index};#{:02x}5577", index * 13));
        }
        let before = STATE.read().unwrap().palette.clone();
        assert!(before.foreground_known && before.background_known && before.ansi_known);
        let before_styles = roles().into_iter().map(Theme::style).collect::<Vec<_>>();
        let before_panel = Theme::panel();
        assert_ne!(before_panel.bg, Some(Color::Reset));

        // Setup has already learned the real terminal palette. The session UI
        // initializes a second input owner, but its replies may be delayed or
        // absent: every role must keep its previous color in the meantime.
        initialize().unwrap();
        let after = STATE.read().unwrap().palette.clone();
        assert!(after.foreground_known && after.background_known && after.ansi_known);
        assert_eq!(after.foreground, before.foreground);
        assert_eq!(after.background, before.background);
        assert_eq!(after.colors, before.colors);
        assert_eq!(after.truecolor, before.truecolor);
        assert_eq!(after.limit, before.limit);
        assert_eq!(
            roles().into_iter().map(Theme::style).collect::<Vec<_>>(),
            before_styles
        );

        // Retaining the old palette must not suppress real changes from fresh
        // session/focus replies when they eventually arrive.
        let mut session_probe = ColorProbe::default();
        assert!(session_probe.apply("11;#101112"));
        assert_ne!(Theme::panel(), before_panel);
        assert_eq!(STATE.read().unwrap().palette.background, [16, 17, 18]);
        return;
    }

    // Theme state and terminal capabilities are process-global; do not mutate
    // them in parallel with the regular renderer/theme tests.
    let home = tempfile::tempdir().unwrap();
    let test = concat!(
        module_path!(),
        "::reinitialization_preserves_probed_palette_until_fresh_replies_arrive"
    );
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test.split_once("::").unwrap().1, "--nocapture"])
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor")
        .env_remove("TMUX")
        .env(MARKER, "1")
        .output()
        .unwrap();
    assert!(
        output.status.success()
            && String::from_utf8_lossy(&output.stdout).contains("running 1 test"),
        "Theme handoff regression failed ({}):\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout)
            .matches("\x1b]10;?")
            .count(),
        2,
        "Both initial setup and session startup must still request fresh colors"
    );
}

#[test]
fn every_default_role_resolves_and_has_a_valid_parent() {
    let recipes = Recipes::default();
    for role in roles() {
        for foreground in [false, true] {
            let recipe = recipes.recipe(role, foreground);
            assert!((0.0..=1.0).contains(&recipe.mix));
            if let Base::Ansi(index) = recipe.base {
                assert!(index < 16);
                assert_ne!(index, 7, "{role:?} should use terminal.foreground");
            }
            let _ = recipes.recipe(role.parent(), foreground);
        }
        for palette in [Palette::default(), palette([32; 3], [255; 3], true, 256)] {
            let style = style(role, &palette, &recipes);
            assert!(style.fg.is_some() && style.bg.is_some());
            let _ = overlay(role, &palette, &recipes);
            let _ = fragment(role, &palette, &recipes);
        }
    }
    for removed in ["thinking", "thinkingBorder"] {
        assert!(serde_json::from_value::<Role>(serde_json::json!(removed)).is_err());
    }
}

#[test]
fn neutral_text_uses_terminal_defaults_not_white_slots() {
    let recipes = Recipes::default();
    for truecolor in [false, true] {
        for limit in [8, 16, 256] {
            let mut palette = palette([32; 3], [255; 3], truecolor, limit);
            palette.colors[7] = [255; 3];
            palette.colors[15] = [255; 3];
            for role in [
                Role::Compaction,
                Role::MarkdownQuote,
                Role::MarkdownHeadingMeta,
                Role::MarkdownHtml,
                Role::MarkdownFootnoteDef,
                Role::MarkdownImageAlt,
                Role::Code,
                Role::Variable,
                Role::Operator,
                Role::Punctuation,
            ] {
                assert_eq!(
                    color(role, true, &palette, &recipes),
                    Color::Reset,
                    "{role:?}"
                );
            }
        }
    }
}

#[test]
fn tool_text_is_between_body_and_command_colors() {
    let recipes = Recipes::default();
    for role in [Role::Tool, Role::ToolName] {
        let foreground = recipes.recipe(role, true);
        assert_eq!(foreground.base, Base::Foreground);
        assert_eq!(foreground.mix, 0.3);
        assert_eq!(foreground.contrast, 4.5);
        for (fg, bg) in [([229; 3], [0; 3]), ([0; 3], [255; 3])] {
            let palette = palette(fg, bg, true, 256);
            let rgb = palette
                .rgb(color(role, true, &palette, &recipes), true)
                .unwrap();
            let command = palette
                .rgb(color(Role::ToolCommand, true, &palette, &recipes), true)
                .unwrap();
            assert!(color_math::distance(rgb, bg) < color_math::distance(fg, bg));
            assert!(color_math::distance(rgb, bg) > color_math::distance(command, bg));
            assert_readable(role, &palette, &recipes);
        }
    }
}

#[test]
fn worked_uses_muted_terminal_foreground_and_inherits_background() {
    let recipes = Recipes::default();
    let foreground = recipes.recipe(Role::Worked, true);
    assert!(matches!(foreground.base, Base::Foreground));
    assert_eq!(foreground.mix, 0.6);
    assert_eq!(foreground.contrast, 2.0);
    assert!(matches!(
        recipes.recipe(Role::Worked, false).base,
        Base::Inherit
    ));
}

#[test]
fn panels_and_muted_text_follow_both_terminal_channels() {
    let recipes = Recipes::default();
    for (fg, bg) in [
        ([229; 3], [0; 3]),
        ([0; 3], [255; 3]),
        ([35, 45, 60], [250, 240, 220]),
    ] {
        let palette = palette(fg, bg, true, 256);
        for (role, amount) in [
            (Role::User, 0.05),
            (Role::Input, 0.1),
            (Role::Selected, 0.22),
            (Role::InputSelection, 0.3),
        ] {
            let expected = mix(bg, fg, amount);
            assert_eq!(
                background(role, &palette, &recipes),
                Color::Rgb(expected[0], expected[1], expected[2])
            );
            assert_ne!(expected, bg);
        }
        for role in [
            Role::Context,
            Role::ContextDetail,
            Role::Worked,
            Role::Tool,
            Role::ToolName,
            Role::Model,
            Role::Path,
            Role::ToolCommand,
            Role::Comment,
        ] {
            assert_readable(role, &palette, &recipes);
            let rgb = palette
                .rgb(color(role, true, &palette, &recipes), true)
                .unwrap();
            assert_ne!(rgb, fg, "{role:?} should be muted");
            assert!(color_math::distance(rgb, bg) < color_math::distance(fg, bg));
        }
    }
}

#[test]
fn all_semantic_colors_meet_contrast_in_light_dark_and_warm_themes() {
    let recipes = Recipes::default();
    for (fg, bg) in [
        ([229; 3], [0; 3]),
        ([0; 3], [255; 3]),
        ([40, 35, 30], [250, 240, 220]),
    ] {
        for truecolor in [false, true] {
            let palette = palette(fg, bg, truecolor, 256);
            for role in roles() {
                assert_readable(role, &palette, &recipes);
            }
            let warning = palette
                .rgb(color(Role::Warning, true, &palette, &recipes), true)
                .unwrap();
            if bg == [255; 3] {
                assert_ne!(warning, [255, 255, 0]);
                assert!(warning[0] > warning[2] && warning[1] > warning[2]);
            }
        }
    }
}

#[test]
fn selected_status_uses_selected_background_not_terminal_background() {
    let recipes = Recipes::default();
    for bg in [[0; 3], [255; 3]] {
        let fg = if bg == [0; 3] { [255; 3] } else { [0; 3] };
        for truecolor in [false, true] {
            let mut palette = palette(fg, bg, truecolor, 256);
            // Include intentionally poor/customized palette entries.
            palette.colors[1] = [250, 200, 200];
            palette.colors[2] = [220, 250, 220];
            palette.colors[6] = [200, 250, 250];
            for role in [
                Role::Selected,
                Role::InputSelection,
                Role::TaskRunningSelected,
                Role::TaskCompletedSelected,
                Role::TaskFailedSelected,
                Role::TaskCancelledSelected,
            ] {
                assert_readable(role, &palette, &recipes);
            }
        }
    }
    let recipes = merged(r##"{"colors":{"selected":{"background":"#808080"}}}"##);
    let palette = palette([229; 3], [0; 3], true, 256);
    for role in [
        Role::Selected,
        Role::TaskRunningSelected,
        Role::TaskCompletedSelected,
        Role::TaskFailedSelected,
    ] {
        assert_readable(role, &palette, &recipes);
        assert_eq!(
            color(role, false, &palette, &recipes),
            Color::Rgb(128, 128, 128)
        );
    }
}

#[test]
fn limited_palettes_keep_panels_clear_and_selections_reversed() {
    let recipes = Recipes::default();
    for limit in [8, 16] {
        for bg in [[0; 3], [255; 3]] {
            let fg = if bg == [0; 3] { [229; 3] } else { [0; 3] };
            let palette = palette(fg, bg, false, limit);
            for role in [Role::User, Role::Input] {
                assert_eq!(background(role, &palette, &recipes), Color::Reset);
            }
            for role in [
                Role::Selected,
                Role::InputSelection,
                Role::TaskRunningSelected,
            ] {
                assert_eq!(
                    style(role, &palette, &recipes),
                    Style::default()
                        .fg(Color::Reset)
                        .bg(Color::Reset)
                        .add_modifier(Modifier::REVERSED)
                );
            }
            for role in [Role::Accent, Role::Warning, Role::Context, Role::Path] {
                assert_readable(role, &palette, &recipes);
            }
        }
    }
}

#[test]
fn unknown_palette_does_not_turn_dark_guesses_into_painted_panels() {
    let recipes = Recipes::default();
    let mut palette = Palette {
        truecolor: true,
        ..Palette::default()
    };
    for stage in 0..2 {
        if stage == 1 {
            palette.background_known = true;
        }
        assert_eq!(color(Role::Input, false, &palette, &recipes), Color::Reset);
        assert_eq!(color(Role::Path, true, &palette, &recipes), Color::Reset);
        assert!(
            style(Role::Selected, &palette, &recipes)
                .add_modifier
                .contains(Modifier::REVERSED)
        );
        assert_eq!(
            color(Role::Warning, true, &palette, &recipes),
            Color::Indexed(11)
        );
    }
    palette.foreground_known = true;
    assert!(
        !style(Role::Selected, &palette, &recipes)
            .add_modifier
            .contains(Modifier::REVERSED)
    );
    assert!(matches!(
        color(Role::Input, false, &palette, &recipes),
        Color::Rgb(..)
    ));
}

#[test]
fn explicit_modes_supply_fallbacks_without_overwriting_probed_channels() {
    for mode in [Mode::Light, Mode::Dark] {
        let mut palette = Palette::default();
        palette.apply_mode(mode);
        assert!(palette.foreground_known && palette.background_known && palette.ansi_known);
        let recipes = Recipes::default();
        for role in [Role::Input, Role::Warning, Role::Selected] {
            assert_readable(role, &palette, &recipes);
        }
        let mut probed = Palette {
            foreground: [10, 20, 30],
            foreground_known: true,
            ..Palette::default()
        };
        probed.apply_mode(mode);
        assert_eq!(probed.foreground, [10, 20, 30]);
    }
    let mut palette = Palette::default();
    palette.apply_mode(Mode::Auto);
    assert!(!palette.background_known);
}

#[test]
fn quantization_preserves_contrast_and_neutrality() {
    let palette = palette([255; 3], [0; 3], false, 8);
    assert!(matches!(
        palette.output([127; 3], Some(([0; 3], 4.5))),
        Color::Indexed(7)
    ));
    let output = palette.output([255, 255, 0], Some(([255; 3], 4.5)));
    assert!(contrast(palette.rgb(output, true).unwrap(), [255; 3]) >= 4.5);
    let mut impossible = palette.clone();
    impossible.colors[..8].fill([255; 3]);
    assert_eq!(
        impossible.output([100; 3], Some(([255; 3], 4.5))),
        Color::Reset
    );
    let unknown = Palette {
        limit: 16,
        ..Palette::default()
    };
    assert_eq!(unknown.output([128; 3], None), Color::Reset);
}

#[test]
fn explicit_hex_colors_are_exact_on_all_palettes_and_never_corrected() {
    let recipes = merged(
        r##"{"colors":{"selected":{"foreground":"#AaBbCc","background":"#ffffff"},"warning":{"foreground":"#ffff00"}}}"##,
    );
    for truecolor in [false, true] {
        for limit in [8, 16, 256] {
            let palette = palette([0; 3], [255; 3], truecolor, limit);
            assert_eq!(
                style(Role::Selected, &palette, &recipes),
                Style::default()
                    .fg(Color::Rgb(170, 187, 204))
                    .bg(Color::Rgb(255, 255, 255))
            );
            assert_eq!(
                color(Role::Warning, true, &palette, &recipes),
                Color::Rgb(255, 255, 0)
            );
        }
    }
    // An explicit foreground is not reversed by the unprobed selection fallback.
    let recipes = merged(r##"{"colors":{"selected":{"foreground":"#123456"}}}"##);
    assert!(
        !style(Role::Selected, &Palette::default(), &recipes)
            .add_modifier
            .contains(Modifier::REVERSED)
    );
}

#[test]
fn full_access_has_an_independent_warning_colored_recipe() {
    let defaults = Recipes::default();
    assert_eq!(defaults.recipe(Role::FullAccess, true).base, Base::Ansi(11));
    assert_eq!(defaults.recipe(Role::FullAccess, true).contrast, 4.5);
    assert_eq!(defaults.recipe(Role::FullAccess, false).base, Base::Inherit);

    let recipes = merged(r##"{"colors":{"fullAccess":{"foreground":"#123456"}}}"##);
    assert_eq!(
        style(Role::FullAccess, &Palette::default(), &recipes).fg,
        Some(Color::Rgb(18, 52, 86))
    );
    assert_eq!(
        recipes.recipe(Role::Warning, true),
        defaults.recipe(Role::Warning, true)
    );
}

#[test]
fn recipe_overrides_merge_partially_and_can_disable_correction() {
    let recipes = merged(
        r##"{"colors":{"input":{"background":{"mix":0.15}},"warning":{"foreground":{"contrast":0}}}}"##,
    );
    assert_eq!(recipes.recipe(Role::Input, false).base, Base::Background);
    assert_eq!(recipes.recipe(Role::Input, false).mix, 0.15);
    assert_eq!(recipes.recipe(Role::Warning, true).base, Base::Ansi(11));
    let palette = palette([0; 3], [255; 3], true, 256);
    assert_eq!(
        color(Role::Warning, true, &palette, &recipes),
        Color::Indexed(11)
    );
    assert_eq!(recipes.recipe(Role::User, false).mix, 0.05);
}

#[test]
fn inheritance_preserves_explicit_parent_colors_and_transparent_fragments() {
    let recipes = merged(
        r##"{"colors":{"tool":{"foreground":"#445566","background":"#112233"},"toolName":{"foreground":{"base":"inherit"}},"selected":{"foreground":"#123456","background":"#654321"},"taskRunningSelected":{"foreground":{"base":"inherit"}}}}"##,
    );
    let palette = Palette::default();
    assert_eq!(
        color(Role::ToolName, true, &palette, &recipes),
        Color::Rgb(68, 85, 102)
    );
    assert_eq!(
        color(Role::ToolName, false, &palette, &recipes),
        Color::Rgb(17, 34, 51)
    );
    assert_eq!(
        fragment(Role::ToolName, &palette, &recipes),
        Style::default().fg(Color::Rgb(68, 85, 102))
    );
    assert_eq!(
        overlay(Role::TaskRunningSelected, &palette, &recipes),
        Style::default()
    );
    assert_eq!(
        style(Role::TaskRunningSelected, &palette, &recipes),
        style(Role::Selected, &palette, &recipes)
    );
    for role in [
        Role::MarkdownStrong,
        Role::MarkdownEmphasis,
        Role::MarkdownTableCell,
    ] {
        assert_eq!(overlay(role, &palette, &recipes), Style::default());
    }
    let recipes =
        merged(r##"{"colors":{"keyword":{"foreground":"#123456","background":"#654321"}}}"##);
    assert_eq!(
        fragment(Role::Keyword, &palette, &recipes),
        Style::default()
            .fg(Color::Rgb(18, 52, 86))
            .bg(Color::Rgb(101, 67, 33))
    );
}

#[test]
fn inherited_foreground_is_corrected_against_child_background() {
    let recipes = merged(
        r##"{"colors":{"assistant":{"foreground":{"base":"ansi.11","contrast":4.5}},"markdownStrong":{"background":"#ffffff"}}}"##,
    );
    let palette = palette([229; 3], [0; 3], true, 256);
    assert_eq!(
        color(Role::Assistant, true, &palette, &recipes),
        Color::Indexed(11)
    );
    assert_readable(Role::MarkdownStrong, &palette, &recipes);
    assert_eq!(
        overlay(Role::MarkdownStrong, &palette, &recipes).fg,
        style(Role::MarkdownStrong, &palette, &recipes).fg
    );
    assert_ne!(
        color(Role::MarkdownStrong, true, &palette, &recipes),
        Color::Indexed(11)
    );
}

#[test]
fn inline_semantic_colors_use_the_enclosing_panel_background() {
    let recipes = merged(r##"{"colors":{"input":{"background":"#ffffff"}}}"##);
    let palette = palette([229; 3], [0; 3], true, 256);
    let warning = on(Role::Warning, Role::Input, &palette, &recipes);
    assert_eq!(warning.bg, None);
    let fg = palette.rgb(warning.fg.unwrap(), true).unwrap();
    assert!(contrast(fg, [255; 3]) >= 4.5);
    assert_ne!(warning.fg, style(Role::Warning, &palette, &recipes).fg);
}

#[test]
fn unknown_roles_and_root_fields_are_ignored_but_invalid_recipes_are_not() {
    assert!(Recipes::merged(r##"{"palette":{},"colors":{"futureRole":null}}"##).is_ok());
    for overrides in [
        "[]",
        "null",
        "42",
        r##"{"algorithm":"weighted-rgb-lightness-v1"}"##,
        r##"{"mode":"nope"}"##,
        r##"{"colors":{"input":{"background":{"lightness":0.1}}}}"##,
        r##"{"colors":{"surface":{"foreground":{"base":"inherit"}}}}"##,
        r##"{"colors":{"surface":{"background":{"base":"inherit"}}}}"##,
        r##"{"colors":null}"##,
        r##"{"colors":{"user":{"foreground":null}}}"##,
    ] {
        assert!(Recipes::merged(overrides).is_err(), "{overrides}");
    }
    for base in ["ansi.256", "ansi.-1", "ansi.x", "ansi.", "terminal.fg"] {
        let value = serde_json::json!({"colors":{"user":{"foreground":{"base":base}}}});
        assert!(Recipes::merged(&value.to_string()).is_err(), "{base}");
    }
    for hex in ["#bad", "#1234567", "#GGGGGG", "123456", ""] {
        let value = serde_json::json!({"colors":{"user":{"foreground":hex}}});
        assert!(Recipes::merged(&value.to_string()).is_err(), "{hex}");
    }
    for (field, values) in [
        ("mix", vec![-0.1, 1.1]),
        ("contrast", vec![-1.0, 0.5, 21.1]),
    ] {
        for value in values {
            let mut overrides = serde_json::json!({"colors":{"user":{"foreground":{}}}});
            overrides["colors"]["user"]["foreground"][field] = serde_json::json!(value);
            assert!(
                Recipes::merged(&overrides.to_string()).is_err(),
                "{overrides}"
            );
        }
    }
    assert!(
        Recipes::merged(
            r##"{"colors":{"user":{"foreground":{"base":"ansi.255","mix":1,"contrast":21}}}}"##
        )
        .is_ok()
    );
}

#[test]
fn cached_styles_rebuild_after_late_palette_and_theme_changes() {
    let mut state = ThemeState::default();
    state.rebuild();
    assert_eq!(state.styles[&Role::Context].fragment.fg, Some(Color::Reset));
    assert!(
        state.styles[&Role::Selected]
            .full
            .add_modifier
            .contains(Modifier::REVERSED)
    );
    let mut probe = query::Probe::default();
    assert!(probe.apply("10;#000000", &mut state.palette));
    assert!(probe.apply("11;#ffffff", &mut state.palette));
    state.rebuild();
    assert!(
        !state.styles[&Role::Selected]
            .full
            .add_modifier
            .contains(Modifier::REVERSED)
    );
    assert_ne!(state.styles[&Role::Context].fragment.fg, Some(Color::Reset));
    state.recipes = merged(r##"{"colors":{"toolName":{"foreground":"#123456"}}}"##);
    state.rebuild();
    assert_eq!(
        state.styles[&Role::ToolName].full.fg,
        Some(Color::Rgb(18, 52, 86))
    );
    for role in roles() {
        assert_eq!(
            state.styles[&role].full,
            style(role, &state.palette, &state.recipes)
        );
        assert_eq!(
            state.styles[&role].overlay,
            overlay(role, &state.palette, &state.recipes)
        );
        assert_eq!(
            state.styles[&role].fragment,
            fragment(role, &state.palette, &state.recipes)
        );
    }
}

#[test]
fn load_theme_defaults_overrides_and_error_context() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("theme.json");
    let defaults = Recipes::load(&path).unwrap();
    for role in roles() {
        assert_eq!(
            defaults.recipe(role, true),
            Recipes::default().recipe(role, true)
        );
    }
    std::fs::write(
        &path,
        r##"{"mode":"light","colors":{"accent":{"foreground":"#00ff00"}}}"##,
    )
    .unwrap();
    let recipes = Recipes::load(&path).unwrap();
    assert!(recipes.mode == Mode::Light);
    assert_eq!(
        recipes.recipe(Role::Accent, true).base,
        Base::Rgb([0, 255, 0])
    );
    for bad in [
        "{not json",
        "[]",
        r##"{"colors":{"user":{"foreground":"#bad"}}}"##,
    ] {
        std::fs::write(&path, bad).unwrap();
        let error = Recipes::load(&path).err().unwrap();
        assert_eq!(error.kind(), ErrorKind::InvalidData);
        assert!(error.to_string().contains(&path.display().to_string()));
    }
    assert!(Recipes::load(directory.path()).is_err());
}

#[test]
fn diff_colors_are_subdued_but_readable_on_dark_and_light_backgrounds() {
    let recipes = Recipes::default();
    for (fg, bg) in [
        ([229; 3], [0; 3]),
        ([229; 3], [24, 24, 28]),
        ([0; 3], [255; 3]),
        ([40, 35, 30], [250, 240, 220]),
    ] {
        for truecolor in [true, false] {
            let palette = palette(fg, bg, truecolor, 256);
            for (diff, task) in [
                (Role::DiffAdded, Role::TaskCompleted),
                (Role::DiffRemoved, Role::TaskFailed),
            ] {
                assert_readable(diff, &palette, &recipes);
                let diff_rgb = palette
                    .rgb(color(diff, true, &palette, &recipes), true)
                    .unwrap();
                let task_rgb = palette
                    .rgb(color(task, true, &palette, &recipes), true)
                    .unwrap();
                assert!(
                    contrast(diff_rgb, bg) < contrast(task_rgb, bg),
                    "{diff:?} should be subtler than {task:?} on {bg:?}: {diff_rgb:?} vs {task_rgb:?}"
                );
                assert_eq!(fragment(diff, &palette, &recipes).bg, None);
            }
        }
    }
}

#[test]
fn diff_roles_defaults_and_user_overrides_work_independently_from_task_roles() {
    let recipes = Recipes::default();

    // Default hierarchy and channels
    assert_eq!(Role::DiffAdded.parent(), Role::Tool);
    assert_eq!(Role::DiffRemoved.parent(), Role::Tool);
    assert_ne!(Role::DiffAdded.parent(), Role::TaskCompleted.parent());
    assert_ne!(Role::DiffRemoved.parent(), Role::TaskFailed.parent());

    let added_fg = recipes.recipe(Role::DiffAdded, true);
    assert_eq!(added_fg.base, Base::Ansi(2));
    assert_eq!(added_fg.mix, 0.3);
    assert_eq!(added_fg.contrast, 3.0);
    assert_eq!(recipes.recipe(Role::DiffAdded, false).base, Base::Inherit);

    let removed_fg = recipes.recipe(Role::DiffRemoved, true);
    assert_eq!(removed_fg.base, Base::Ansi(1));
    assert_eq!(removed_fg.mix, 0.3);
    assert_eq!(removed_fg.contrast, 3.0);
    assert_eq!(recipes.recipe(Role::DiffRemoved, false).base, Base::Inherit);

    // Readability across diverse palettes and transparent fragment background
    for (fg, bg) in [
        ([229; 3], [0; 3]),
        ([0; 3], [255; 3]),
        ([40, 35, 30], [250, 240, 220]),
    ] {
        let palette = palette(fg, bg, true, 256);
        assert_readable(Role::DiffAdded, &palette, &recipes);
        assert_readable(Role::DiffRemoved, &palette, &recipes);

        let added_frag = fragment(Role::DiffAdded, &palette, &recipes);
        let removed_frag = fragment(Role::DiffRemoved, &palette, &recipes);
        assert_eq!(added_frag.bg, None);
        assert_eq!(removed_frag.bg, None);
        assert!(added_frag.fg.is_some());
        assert!(removed_frag.fg.is_some());
    }

    // Overriding diff roles does not affect task roles
    let diff_override = merged(
        r##"{"colors":{"diffAdded":{"foreground":"#00aa22"},"diffRemoved":{"foreground":"#ee1122"}}}"##,
    );
    let palette = palette([229; 3], [0; 3], true, 256);
    assert_eq!(
        color(Role::DiffAdded, true, &palette, &diff_override),
        Color::Rgb(0, 170, 34)
    );
    assert_eq!(
        color(Role::DiffRemoved, true, &palette, &diff_override),
        Color::Rgb(238, 17, 34)
    );
    assert_eq!(
        diff_override.recipe(Role::TaskCompleted, true),
        recipes.recipe(Role::TaskCompleted, true)
    );
    assert_eq!(
        diff_override.recipe(Role::TaskFailed, true),
        recipes.recipe(Role::TaskFailed, true)
    );

    // Overriding task roles does not affect diff roles
    let task_override = merged(
        r##"{"colors":{"taskCompleted":{"foreground":"#336699"},"taskFailed":{"foreground":"#996633"}}}"##,
    );
    assert_eq!(
        color(Role::TaskCompleted, true, &palette, &task_override),
        Color::Rgb(51, 102, 153)
    );
    assert_eq!(
        color(Role::TaskFailed, true, &palette, &task_override),
        Color::Rgb(153, 102, 51)
    );
    assert_eq!(
        task_override.recipe(Role::DiffAdded, true),
        recipes.recipe(Role::DiffAdded, true)
    );
    assert_eq!(
        task_override.recipe(Role::DiffRemoved, true),
        recipes.recipe(Role::DiffRemoved, true)
    );

    // Tool parent background inheritance
    let tool_bg_override = merged(r##"{"colors":{"tool":{"background":"#223344"}}}"##);
    assert_eq!(
        color(Role::DiffAdded, false, &palette, &tool_bg_override),
        Color::Rgb(34, 51, 68)
    );
    assert_eq!(
        color(Role::DiffRemoved, false, &palette, &tool_bg_override),
        Color::Rgb(34, 51, 68)
    );
    assert_eq!(
        fragment(Role::DiffAdded, &palette, &tool_bg_override).bg,
        None
    );
    assert_eq!(
        fragment(Role::DiffRemoved, &palette, &tool_bg_override).bg,
        None
    );
    assert_ne!(
        color(Role::TaskCompleted, false, &palette, &tool_bg_override),
        Color::Rgb(34, 51, 68)
    );

    // Explicit background override on diffAdded is honored by fragment
    let explicit_bg = merged(r##"{"colors":{"diffAdded":{"background":"#112211"}}}"##);
    assert_eq!(
        fragment(Role::DiffAdded, &palette, &explicit_bg).bg,
        Some(Color::Rgb(17, 34, 17))
    );
}
