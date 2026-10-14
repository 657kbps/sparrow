use super::*;
use std::io::ErrorKind;

/// Build recipes from a partial JSON override merged over the embedded defaults.
fn merged(overrides: &str) -> Recipes {
    Recipes::merged(overrides).unwrap_or_else(|error| panic!("theme must parse: {error}"))
}

/// The overrides must be rejected; return the error for message assertions.
fn invalid(overrides: &str) -> serde_json::Error {
    Recipes::merged(overrides)
        .err()
        .expect("theme must be rejected")
}

fn truecolor() -> Palette {
    Palette {
        truecolor: true,
        ..Palette::default()
    }
}

fn limited() -> Palette {
    Palette {
        truecolor: false,
        limit: 8,
        ..Palette::default()
    }
}

#[test]
fn embedded_defaults_parse_and_every_role_resolves() {
    let export: serde_json::Value =
        serde_json::from_str(include_str!("colors.json")).expect("colors.json must parse");
    let colors = export["colors"].as_object().expect("colors must be a map");
    assert!(!colors.is_empty());
    let recipes = Recipes::default();
    let palette = Palette::default();
    for key in colors.keys() {
        for channel in ["foreground", "background"] {
            assert!(
                colors[key][channel].is_object(),
                "{key}.{channel} must use a palette recipe"
            );
        }
        let role: Role = serde_json::from_value(serde_json::Value::String(key.clone()))
            .unwrap_or_else(|error| panic!("{key} is not a role: {error}"));
        for foreground in [true, false] {
            let recipe = recipes.recipe(role, foreground);
            if let Base::Ansi(index) = recipe.base {
                assert!(index < 16, "{key} must use only the basic 16 ANSI colors");
            }
            assert!(
                (-1.0..=1.0).contains(&recipe.lightness),
                "{key} lightness out of bounds"
            );
            let style = style(role, &palette, &recipes);
            assert!(style.fg.is_some(), "{key} foreground must resolve");
            assert!(style.bg.is_some(), "{key} background must resolve");
            let _ = overlay(role, &palette, &recipes);
        }
        // Inheritance walks parents, so they must resolve as well.
        for foreground in [true, false] {
            let _ = recipes.recipe(role.parent(), foreground);
        }
    }
    // An empty override leaves the embedded defaults intact.
    let empty = merged("{}");
    for foreground in [true, false] {
        assert_eq!(
            empty.recipe(Role::Surface, foreground),
            recipes.recipe(Role::Surface, foreground)
        );
    }
}

#[test]
fn approved_recipe_uses_nearest_palette_fallback() {
    let recipes = Recipes::default();
    let mut palette = Palette {
        foreground: [255; 3],
        background: [29, 29, 32],
        truecolor: true,
        ..Palette::default()
    };
    palette.colors[1] = [192, 28, 40];
    palette.colors[2] = [46, 194, 126];
    palette.colors[4] = [30, 120, 228];
    assert_eq!(
        color(Role::Input, false, &palette, &recipes),
        Color::Rgb(51, 51, 56)
    );
    assert_eq!(
        color(Role::User, false, &palette, &recipes),
        Color::Rgb(40, 40, 44)
    );
    assert_eq!(
        color(Role::Surface, false, &palette, &recipes),
        Color::Reset
    );
    assert_eq!(
        color(Role::Tool, false, &palette, &recipes),
        color(Role::Surface, false, &palette, &recipes)
    );
    assert_eq!(
        color(Role::Tool, true, &palette, &recipes),
        Color::Indexed(7)
    );
    assert_eq!(
        color(Role::ToolName, true, &palette, &recipes),
        Color::Indexed(7)
    );
    assert_eq!(
        color(Role::ToolCommand, true, &palette, &recipes),
        Color::Indexed(8)
    );
    assert_eq!(
        color(Role::Thinking, true, &palette, &recipes),
        Color::Indexed(7)
    );
    assert_eq!(
        color(Role::Compaction, true, &palette, &recipes),
        Color::Indexed(7)
    );
    assert_eq!(
        color(Role::MarkdownHeading, true, &palette, &recipes),
        Color::Indexed(12)
    );
    assert_eq!(
        color(Role::MarkdownInlineCode, true, &palette, &recipes),
        Color::Indexed(2)
    );
    for (role, index) in [
        (Role::Code, 15),
        (Role::Keyword, 13),
        (Role::Function, 12),
        (Role::String, 2),
        (Role::Number, 11),
        (Role::Type, 3),
        (Role::Comment, 8),
        (Role::Constant, 11),
        (Role::Variable, 7),
        (Role::Property, 6),
        (Role::Operator, 7),
        (Role::Punctuation, 7),
        (Role::Escape, 11),
        (Role::Builtin, 6),
        (Role::Tag, 12),
        (Role::Attribute, 3),
    ] {
        assert_eq!(color(role, true, &palette, &recipes), Color::Indexed(index));
        assert_eq!(recipes.recipe(role, true).lightness, 0.0);
        assert!(matches!(recipes.recipe(role, false).base, Base::Inherit));
        assert_eq!(recipes.recipe(role, false).lightness, 0.0);
    }
    palette.truecolor = false;
    assert_eq!(palette.output([51, 51, 56]), Color::Indexed(236));
    palette.colors[42] = [51, 51, 56];
    assert_eq!(palette.output([51, 51, 56]), Color::Indexed(42));
    palette.limit = 16;
    assert!(matches!(
        palette.output([51, 51, 56]),
        Color::Indexed(0..=15)
    ));
}

#[test]
fn limited_palette_keeps_gray_text_neutral_and_panels_background_free() {
    let palette = Palette {
        limit: 8,
        ..Palette::default()
    };
    let recipes = Recipes::default();
    assert_eq!(palette.output([127; 3]), Color::Indexed(7));
    assert_eq!(
        color(Role::Path, true, &palette, &recipes),
        Color::Indexed(7)
    );
    assert_eq!(color(Role::Input, false, &palette, &recipes), Color::Reset);
    assert_eq!(color(Role::User, false, &palette, &recipes), Color::Reset);
}

#[test]
fn lightness_handles_black_and_boundaries() {
    assert_eq!(palette::adjust([0; 3], 0.1), [25; 3]);
    assert_eq!(palette::adjust([29, 29, 32], -0.1), [26, 26, 28]);
    assert_eq!(palette::adjust([255, 0, 0], 1.0), [255, 0, 0]);
    assert_eq!(palette::adjust([29, 29, 32], 0.0), [29, 29, 32]);
}

#[test]
fn partial_overrides_keep_channel_and_role_defaults() {
    let defaults = Recipes::default();
    let recipes = merged(r##"{"colors":{"user":{"foreground":"#010203"}}}"##);
    // The overridden channel replaces its default wholesale.
    assert_eq!(recipes.recipe(Role::User, true).base, Base::Rgb([1, 2, 3]));
    assert_eq!(recipes.recipe(Role::User, true).lightness, 0.0);
    // The sibling channel of the same role keeps its default.
    assert_eq!(
        recipes.recipe(Role::User, false),
        defaults.recipe(Role::User, false)
    );
    // Unrelated roles keep their defaults.
    for role in [Role::Surface, Role::Input, Role::Assistant, Role::Accent] {
        for foreground in [true, false] {
            assert_eq!(
                recipes.recipe(role, foreground),
                defaults.recipe(role, foreground),
                "{role:?}"
            );
        }
    }
}

#[test]
fn lightness_only_override_keeps_base() {
    let recipes = merged(r##"{"colors":{"input":{"background":{"lightness":0.5}}}}"##);
    let background = recipes.recipe(Role::Input, false);
    assert_eq!(background.base, Base::Background);
    assert_eq!(background.lightness, 0.5);
    // A role sharing the same default channel is untouched.
    assert_eq!(recipes.recipe(Role::User, false).lightness, 0.05);
    // The base still resolves through the terminal background.
    assert_eq!(
        color(Role::Input, false, &truecolor(), &recipes),
        Color::Rgb(127, 127, 127)
    );
    let recipes = merged(r##"{"colors":{"context":{"foreground":{"lightness":-0.1}}}}"##);
    let foreground = recipes.recipe(Role::Context, true);
    assert_eq!(foreground.base, Base::Foreground);
    assert_eq!(foreground.lightness, -0.1);
    assert_eq!(
        color(Role::Context, true, &truecolor(), &recipes),
        Color::Rgb(206, 206, 206)
    );
}

#[test]
fn mixed_hex_and_object_recipe_forms() {
    let recipes = merged(
        r##"{
        "colors": {
            "selected": {
                "foreground": "#AaBbCc",
                "background": { "base": "ansi.3", "lightness": 0.2 }
            },
            "code": { "foreground": { "base": "terminal.foreground", "lightness": 0.5 } }
        }
    }"##,
    );
    let palette = truecolor();
    // Mixed-case hex parses to RGB with zero lightness.
    assert_eq!(
        recipes.recipe(Role::Selected, true).base,
        Base::Rgb([170, 187, 204])
    );
    assert_eq!(recipes.recipe(Role::Selected, true).lightness, 0.0);
    // Object form keeps the derived base and its lightness.
    let background = recipes.recipe(Role::Selected, false);
    assert_eq!(background.base, Base::Ansi(3));
    assert_eq!(background.lightness, 0.2);
    assert_eq!(
        color(Role::Selected, true, &palette, &recipes),
        Color::Rgb(170, 187, 204)
    );
    assert_eq!(
        color(Role::Selected, false, &palette, &recipes),
        Color::Rgb(159, 159, 0)
    );
    // Object form on the terminal foreground with a lightness adjustment.
    assert_eq!(
        color(Role::Code, true, &palette, &recipes),
        Color::Rgb(242, 242, 242)
    );
    for (hex, rgb) in [
        ("#ffffff", [255, 255, 255]),
        ("#000000", [0, 0, 0]),
        ("#aAbBcC", [170, 187, 204]),
    ] {
        let recipes = merged(
            &serde_json::json!({ "colors": { "warning": { "foreground": hex } } }).to_string(),
        );
        assert_eq!(recipes.recipe(Role::Warning, true).base, Base::Rgb(rgb));
    }
}

#[test]
fn inheritance_follows_overridden_parent() {
    let defaults = Recipes::default();
    let palette = truecolor();
    // thinkingBorder inherits the thinking foreground.
    assert_eq!(
        color(Role::ThinkingBorder, true, &palette, &defaults),
        color(Role::Thinking, true, &palette, &defaults)
    );
    let recipes = merged(r##"{"colors":{"thinking":{"foreground":"#445566"}}}"##);
    assert_eq!(
        color(Role::Thinking, true, &palette, &recipes),
        Color::Rgb(68, 85, 102)
    );
    assert_eq!(
        color(Role::ThinkingBorder, true, &palette, &recipes),
        Color::Rgb(68, 85, 102)
    );
    // compaction and thinkingBorder inherit the thinking background.
    let recipes = merged(r##"{"colors":{"thinking":{"background":"#445566"}}}"##);
    assert_eq!(
        color(Role::Thinking, false, &palette, &recipes),
        Color::Rgb(68, 85, 102)
    );
    assert_eq!(
        color(Role::Compaction, false, &palette, &recipes),
        Color::Rgb(68, 85, 102)
    );
    assert_eq!(
        color(Role::ThinkingBorder, false, &palette, &recipes),
        Color::Rgb(68, 85, 102)
    );
    // A two-hop chain: markdownStrong.background -> assistant -> surface.
    assert_eq!(
        color(Role::MarkdownStrong, false, &palette, &defaults),
        color(Role::Surface, false, &palette, &defaults)
    );
    let recipes = merged(r##"{"colors":{"surface":{"background":"#101010"}}}"##);
    assert_eq!(
        color(Role::MarkdownStrong, false, &palette, &recipes),
        Color::Rgb(16, 16, 16)
    );
    assert_eq!(
        color(Role::Assistant, false, &palette, &recipes),
        Color::Rgb(16, 16, 16)
    );
}

#[test]
fn explicit_channels_ignore_the_parent() {
    let palette = truecolor();
    // toolName/toolCommand are explicit; overriding tool must not drag them.
    let recipes = merged(r##"{"colors":{"tool":{"foreground":"#010203"}}}"##);
    assert_eq!(
        color(Role::Tool, true, &palette, &recipes),
        Color::Rgb(1, 2, 3)
    );
    assert_eq!(
        color(Role::ToolName, true, &palette, &recipes),
        Color::Indexed(7)
    );
    assert_eq!(
        color(Role::ToolCommand, true, &palette, &recipes),
        Color::Indexed(8)
    );
    // Overriding a parent's explicit channel does not leak into explicit children.
    let recipes = merged(r##"{"colors":{"code":{"foreground":"#445566"}}}"##);
    assert_eq!(
        color(Role::Code, true, &palette, &recipes),
        Color::Rgb(68, 85, 102)
    );
    assert_eq!(
        color(Role::Keyword, true, &palette, &recipes),
        Color::Indexed(13)
    );
    // compaction keeps its explicit foreground while thinkingBorder follows.
    let recipes = merged(r##"{"colors":{"thinking":{"foreground":"#445566"}}}"##);
    assert_eq!(
        color(Role::Compaction, true, &palette, &recipes),
        Color::Indexed(7)
    );
    assert_eq!(
        color(Role::ThinkingBorder, true, &palette, &recipes),
        Color::Rgb(68, 85, 102)
    );
}

#[test]
fn markdown_overlays_respect_explicit_and_inherited_channels() {
    let palette = truecolor();
    let recipes = Recipes::default();
    // Fully inherited roles overlay nothing.
    assert_eq!(
        overlay(Role::MarkdownStrong, &palette, &recipes),
        Style::default()
    );
    assert_eq!(
        overlay(Role::MarkdownEmphasis, &palette, &recipes),
        Style::default()
    );
    assert_eq!(
        overlay(Role::MarkdownTableBorder, &palette, &recipes),
        Style::default()
    );
    // Explicit foregrounds survive; inherited backgrounds do not.
    assert_eq!(
        overlay(Role::MarkdownHeading, &palette, &recipes),
        Style::default().fg(Color::Indexed(12))
    );
    assert_eq!(
        overlay(Role::MarkdownRule, &palette, &recipes),
        Style::default().fg(Color::Reset)
    );
    // The plain style still resolves inherited channels through the parent.
    let style = style(Role::MarkdownStrong, &palette, &recipes);
    assert_eq!(style.fg, Some(Color::Reset));
    assert_eq!(style.bg, Some(Color::Reset));
    // Explicit hex foreground with an inherited background.
    let recipes = merged(r##"{"colors":{"markdownStrong":{"foreground":"#AaBbCc"}}}"##);
    assert_eq!(
        overlay(Role::MarkdownStrong, &palette, &recipes),
        Style::default().fg(Color::Rgb(170, 187, 204))
    );
    // Explicit background with an inherited foreground.
    let recipes = merged(
        r##"{
        "colors": {
            "markdownQuote": {
                "foreground": { "base": "inherit", "lightness": 0 },
                "background": "#101010"
            }
        }
    }"##,
    );
    assert_eq!(
        overlay(Role::MarkdownQuote, &palette, &recipes),
        Style::default().bg(Color::Rgb(16, 16, 16))
    );
}

#[test]
fn explicit_hex_is_rgb_on_any_palette() {
    let recipes = merged(
        r##"{"colors":{"selected":{"foreground":"#202020","background":"#e0e0e0"},"warning":{"foreground":"#ffa500"}}}"##,
    );
    // Explicit hex is user-selected, so it stays truecolor on limited palettes.
    for palette in [&limited(), &truecolor()] {
        assert_eq!(
            color(Role::Selected, true, palette, &recipes),
            Color::Rgb(32, 32, 32)
        );
        assert_eq!(
            color(Role::Selected, false, palette, &recipes),
            Color::Rgb(224, 224, 224)
        );
        assert_eq!(
            color(Role::Warning, true, palette, &recipes),
            Color::Rgb(255, 165, 0)
        );
    }
    // Palette-derived colors still quantize on limited palettes.
    assert_eq!(
        color(Role::Accent, true, &limited(), &recipes),
        Color::Indexed(4)
    );
}

#[test]
fn builtin_colors_use_basic_ansi_indices_and_downgrade_on_limited_palettes() {
    let recipes = Recipes::default();
    let palette = Palette::default();
    for (role, foreground, index) in [
        (Role::Selected, true, 0),
        (Role::Selected, false, 15),
        (Role::Warning, true, 11),
    ] {
        assert_eq!(recipes.recipe(role, foreground).base, Base::Ansi(index));
        assert_eq!(
            color(role, foreground, &palette, &recipes),
            Color::Indexed(index)
        );
        assert_eq!(
            color(role, foreground, &truecolor(), &recipes),
            Color::Indexed(index)
        );
        assert!(matches!(
            color(role, foreground, &limited(), &recipes),
            Color::Indexed(0..=7)
        ));
    }
}

#[test]
fn additional_ui_roles_preserve_default_colors_and_row_backgrounds() {
    let recipes = Recipes::default();
    let palette = Palette::default();
    for (role, index) in [
        (Role::TaskSummary, 6),
        (Role::Worked, 7),
        (Role::TaskRunning, 6),
        (Role::TaskCompleted, 2),
        (Role::TaskFailed, 1),
        (Role::TaskCancelled, 3),
        (Role::MarkdownHeadingMeta, 7),
        (Role::MarkdownMetadata, 8),
        (Role::MarkdownHtml, 7),
        (Role::MarkdownMathInline, 6),
        (Role::MarkdownMathDisplay, 6),
        (Role::MarkdownFootnoteRef, 6),
        (Role::MarkdownFootnoteDef, 7),
        (Role::MarkdownDefinitionTerm, 12),
        (Role::MarkdownImageAlt, 7),
        (Role::MarkdownAlertNote, 6),
        (Role::MarkdownAlertTip, 2),
        (Role::MarkdownAlertImportant, 12),
        (Role::MarkdownAlertWarning, 3),
        (Role::MarkdownAlertCaution, 1),
    ] {
        assert_eq!(
            overlay(role, &palette, &recipes),
            Style::default().fg(Color::Indexed(index)),
            "{role:?}"
        );
    }
    for (role, index) in [
        (Role::TaskRunningSelected, 6),
        (Role::TaskCompletedSelected, 2),
        (Role::TaskFailedSelected, 1),
        (Role::TaskCancelledSelected, 3),
    ] {
        assert_eq!(role.parent(), Role::Selected);
        assert_eq!(recipes.recipe(role, true).base, Base::Ansi(index));
        assert_eq!(recipes.recipe(role, true).lightness, 0.0);
        for palette in [&palette, &limited(), &truecolor()] {
            assert_eq!(
                overlay(role, palette, &recipes),
                Style::default().fg(Color::Indexed(index)),
                "{role:?}"
            );
        }
    }
    assert_eq!(Role::InputSelection.parent(), Role::Input);
    assert_eq!(
        overlay(Role::InputSelection, &palette, &recipes),
        Style::default().bg(Color::Indexed(12))
    );
    for role in [Role::MarkdownDefinitionDescription, Role::MarkdownTableCell] {
        assert_eq!(role.parent(), Role::Assistant);
        assert_eq!(overlay(role, &palette, &recipes), Style::default());
    }
}

#[test]
fn additional_ui_roles_accept_explicit_channel_overrides() {
    let defaults = Recipes::default();
    let palette = Palette::default();
    for key in [
        "taskSummary",
        "worked",
        "inputSelection",
        "taskRunning",
        "taskCompleted",
        "taskFailed",
        "taskCancelled",
        "taskRunningSelected",
        "taskCompletedSelected",
        "taskFailedSelected",
        "taskCancelledSelected",
        "markdownHeadingMeta",
        "markdownMetadata",
        "markdownHtml",
        "markdownMathInline",
        "markdownMathDisplay",
        "markdownFootnoteRef",
        "markdownFootnoteDef",
        "markdownDefinitionTerm",
        "markdownDefinitionDescription",
        "markdownAlertNote",
        "markdownAlertTip",
        "markdownAlertImportant",
        "markdownAlertWarning",
        "markdownAlertCaution",
        "markdownTableCell",
        "markdownImageAlt",
    ] {
        let role: Role = serde_json::from_value(serde_json::json!(key)).unwrap();
        let mut overrides = serde_json::json!({"colors": {}});
        overrides["colors"][key] = serde_json::json!({
            "foreground": "#123456",
            "background": "#654321",
        });
        let recipes = merged(&overrides.to_string());
        assert_eq!(
            overlay(role, &palette, &recipes),
            Style::default()
                .fg(Color::Rgb(18, 52, 86))
                .bg(Color::Rgb(101, 67, 33)),
            "{key}"
        );
        for foreground in [true, false] {
            assert_eq!(
                recipes.recipe(Role::Surface, foreground),
                defaults.recipe(Role::Surface, foreground)
            );
        }
    }
}

#[test]
fn extended_syntax_roles_accept_channel_overrides_and_code_inheritance() {
    for key in [
        "constant",
        "variable",
        "property",
        "operator",
        "punctuation",
        "escape",
        "builtin",
        "tag",
        "attribute",
    ] {
        let role: Role = serde_json::from_value(serde_json::json!(key)).unwrap();
        assert_eq!(role.parent(), Role::Code, "{key}");
        let mut overrides = serde_json::json!({"colors": {}});
        overrides["colors"][key] = serde_json::json!({
            "foreground": "#123456",
            "background": "#654321",
        });
        let recipes = merged(&overrides.to_string());
        for palette in [&limited(), &truecolor()] {
            assert_eq!(
                fragment(role, palette, &recipes),
                Style::default()
                    .fg(Color::Rgb(18, 52, 86))
                    .bg(Color::Rgb(101, 67, 33)),
                "{key}"
            );
        }
        overrides["colors"]["code"] = serde_json::json!({"foreground": "#abcdef"});
        overrides["colors"][key] = serde_json::json!({
            "foreground": {"base": "inherit"},
            "background": {"base": "inherit"},
        });
        let recipes = merged(&overrides.to_string());
        assert_eq!(
            fragment(role, &truecolor(), &recipes),
            Style::default().fg(Color::Rgb(171, 205, 239)),
            "{key}"
        );
    }
}

#[test]
fn selected_task_recipes_accept_partial_overrides() {
    let recipes =
        merged(r##"{"colors":{"taskRunningSelected":{"foreground":{"base":"ansi.4"}}}}"##);
    assert_eq!(
        overlay(Role::TaskRunningSelected, &Palette::default(), &recipes),
        Style::default().fg(Color::Indexed(4))
    );
    assert_eq!(
        recipes.recipe(Role::TaskCompletedSelected, true),
        Recipes::default().recipe(Role::TaskCompletedSelected, true)
    );
    let recipes =
        merged(r##"{"colors":{"taskRunningSelected":{"foreground":{"lightness":-0.2}}}}"##);
    assert_eq!(
        recipes.recipe(Role::TaskRunningSelected, true).base,
        Base::Ansi(6)
    );
    assert_eq!(
        recipes.recipe(Role::TaskRunningSelected, true).lightness,
        -0.2
    );
    assert_eq!(
        overlay(Role::TaskRunningSelected, &truecolor(), &recipes),
        Style::default().fg(Color::Rgb(0, 102, 102))
    );
}

#[test]
fn selected_task_and_input_selection_inheritance_stays_transparent() {
    let palette = Palette::default();
    let recipes = merged(
        r##"{"colors":{"input":{"foreground":"#123456","background":"#654321"},"selected":{"foreground":"#ffffff","background":"#000000"},"taskRunningSelected":{"foreground":{"base":"inherit"}},"inputSelection":{"background":{"base":"inherit"}}}}"##,
    );
    assert_eq!(
        style(Role::TaskRunningSelected, &palette, &recipes),
        style(Role::Selected, &palette, &recipes)
    );
    assert_eq!(
        overlay(Role::TaskRunningSelected, &palette, &recipes),
        Style::default()
    );
    assert_eq!(
        style(Role::InputSelection, &palette, &recipes),
        style(Role::Input, &palette, &recipes)
    );
    assert_eq!(
        overlay(Role::InputSelection, &palette, &recipes),
        Style::default()
    );
}

#[test]
fn selected_accent_warning_defaults_and_overrides() {
    let palette = truecolor();
    let defaults = Recipes::default();
    assert_eq!(
        style(Role::Selected, &palette, &defaults),
        Style::default()
            .fg(Color::Indexed(0))
            .bg(Color::Indexed(15))
    );
    assert_eq!(
        color(Role::Accent, true, &palette, &defaults),
        Color::Indexed(4)
    );
    assert_eq!(
        color(Role::Warning, true, &palette, &defaults),
        Color::Indexed(11)
    );
    // Accent and warning inherit their backgrounds, so overlays drop them.
    assert_eq!(
        overlay(Role::Accent, &palette, &defaults),
        Style::default().fg(Color::Indexed(4))
    );
    assert_eq!(
        overlay(Role::Warning, &palette, &defaults),
        Style::default().fg(Color::Indexed(11))
    );
    // Overrides: hex, derived and partial channel replacement.
    let recipes = merged(
        r##"{
        "colors": {
            "accent": { "foreground": "#112233" },
            "warning": { "foreground": { "base": "ansi.3", "lightness": 0.2 } },
            "selected": { "foreground": "#ffffff" }
        }
    }"##,
    );
    assert_eq!(
        color(Role::Accent, true, &palette, &recipes),
        Color::Rgb(17, 34, 51)
    );
    assert_eq!(
        color(Role::Warning, true, &palette, &recipes),
        Color::Rgb(159, 159, 0)
    );
    assert_eq!(
        color(Role::Selected, true, &palette, &recipes),
        Color::Rgb(255, 255, 255)
    );
    // The sibling channel keeps its default ANSI index.
    assert_eq!(
        color(Role::Selected, false, &palette, &recipes),
        Color::Indexed(15)
    );
}

#[test]
fn non_object_theme_documents_are_rejected_without_panicking() {
    for overrides in [
        r##"["weighted-rgb-lightness-v1", {}]"##,
        r##"["weighted-rgb-lightness-v1", {"surface":{"foreground":"#ffffff","background":"#000000"}}]"##,
        "[]",
        "null",
        "true",
        "42",
        r##""theme""##,
    ] {
        let error = invalid(overrides);
        assert!(
            error
                .to_string()
                .contains("theme overrides must be an object"),
            "{overrides}: {error}"
        );
    }
}

#[test]
fn unknown_roles_and_fields_are_rejected() {
    let error = invalid(r##"{"colors":{"nope":{"foreground":"#000000","background":"#000000"}}}"##);
    assert!(error.to_string().contains("nope"), "{error}");
    let error = invalid(r##"{"palette":{}}"##);
    assert!(error.to_string().contains("unknown field"), "{error}");
    let error = invalid(r##"{"colors":{"user":{"hint":{"base":"inherit","lightness":0}}}}"##);
    assert!(error.to_string().contains("hint"), "{error}");
    let error = invalid(r##"{"colors":{"user":{"foregound":{"base":"inherit","lightness":0}}}}"##);
    assert!(error.to_string().contains("foregound"), "{error}");
    // Unknown fields inside a recipe object are rejected too.
    assert!(
        Recipes::merged(
            r##"{"colors":{"user":{"foreground":{"base":"inherit","lightness":0,"extra":1}}}}"##
        )
        .is_err()
    );
    // Malformed JSON never reaches the merge.
    assert!(Recipes::merged("{not json").is_err());
}

#[test]
fn invalid_bases_and_hex_colors_are_rejected() {
    for base in [
        "ansi.256",
        "ansi.300",
        "ansi.-1",
        "ansi.1.5",
        "ansi.x",
        "ansi.",
        "terminal.fg",
    ] {
        let overrides =
            serde_json::json!({ "colors": { "user": { "foreground": { "base": base, "lightness": 0 } } } })
                .to_string();
        assert!(
            Recipes::merged(&overrides).is_err(),
            "{base} must be rejected"
        );
    }
    for hex in ["#bad", "#12345", "#1234567", "#GGGGGG", "123456", ""] {
        let overrides =
            serde_json::json!({ "colors": { "user": { "foreground": hex } } }).to_string();
        assert!(
            Recipes::merged(&overrides).is_err(),
            "{hex:?} must be rejected"
        );
    }
    // Highest valid index and full-range hex remain accepted.
    let recipes =
        merged(r##"{"colors":{"user":{"foreground":{"base":"ansi.255","lightness":0}}}}"##);
    assert_eq!(recipes.recipe(Role::User, true).base, Base::Ansi(255));
    let recipes = merged(r##"{"colors":{"user":{"foreground":"#fFfFfF"}}}"##);
    assert_eq!(
        recipes.recipe(Role::User, true).base,
        Base::Rgb([255, 255, 255])
    );
}

#[test]
fn lightness_bounds_and_nulls_are_rejected() {
    for lightness in [-1.5, 1.5, 100.0] {
        let overrides =
            serde_json::json!({ "colors": { "user": { "foreground": { "base": "inherit", "lightness": lightness } } } })
                .to_string();
        let error = Recipes::merged(&overrides).err().expect("out of bounds");
        assert!(
            error.to_string().contains("lightness must be between"),
            "{error}"
        );
    }
    // The bounds themselves are inclusive.
    for lightness in [-1.0, 1.0] {
        let overrides =
            serde_json::json!({ "colors": { "user": { "foreground": { "base": "inherit", "lightness": lightness } } } })
                .to_string();
        assert!(Recipes::merged(&overrides).is_ok(), "{lightness} in bounds");
    }
    for overrides in [
        r##"{"colors":null}"##,
        r##"{"algorithm":null}"##,
        r##"{"colors":{"user":null}}"##,
        r##"{"colors":{"user":{"foreground":null}}}"##,
        r##"{"colors":{"user":{"foreground":{"base":null,"lightness":0}}}}"##,
    ] {
        assert!(Recipes::merged(overrides).is_err(), "{overrides} must fail");
    }
}

#[test]
fn unsupported_algorithm_and_surface_inheritance_are_rejected() {
    for algorithm in ["srgb-gamma-v2", ""] {
        let overrides = serde_json::json!({ "algorithm": algorithm }).to_string();
        let error = Recipes::merged(&overrides)
            .err()
            .expect("unknown algorithm");
        assert!(
            error.to_string().contains("unsupported theme algorithm"),
            "{error}"
        );
    }
    for overrides in [
        r##"{"colors":{"surface":{"foreground":{"base":"inherit","lightness":0}}}}"##,
        r##"{"colors":{"surface":{"background":{"base":"inherit","lightness":0}}}}"##,
    ] {
        let error = Recipes::merged(overrides)
            .err()
            .expect("surface must not inherit");
        assert!(
            error.to_string().contains("surface colors cannot inherit"),
            "{error}"
        );
    }
    // An explicit surface and the pinned algorithm are accepted.
    assert!(
        Recipes::merged(
            r##"{"algorithm":"weighted-rgb-lightness-v1","colors":{"surface":{"foreground":{"base":"terminal.foreground","lightness":0}}}}"##
        )
        .is_ok()
    );
}

#[test]
fn inline_fragments_keep_inherited_backgrounds_transparent() {
    let palette = Palette::default();
    let defaults = Recipes::default();
    for (role, index) in [(Role::Keyword, 13), (Role::ToolName, 7)] {
        assert_eq!(
            fragment(role, &palette, &defaults),
            Style::default().fg(Color::Indexed(index))
        );
    }
    let recipes = merged(
        r##"{"colors":{"keyword":{"background":"#001122"},"toolName":{"background":"#334455"}}}"##,
    );
    assert_eq!(
        fragment(Role::Keyword, &palette, &recipes),
        Style::default()
            .fg(Color::Indexed(13))
            .bg(Color::Rgb(0, 17, 34))
    );
    assert_eq!(
        fragment(Role::ToolName, &palette, &recipes),
        Style::default()
            .fg(Color::Indexed(7))
            .bg(Color::Rgb(51, 68, 85))
    );
}

#[test]
fn base_only_overrides_keep_sibling_defaults() {
    let recipes = merged(r##"{"colors":{"selected":{"foreground":{"base":"ansi.1"}}}}"##);
    assert_eq!(recipes.recipe(Role::Selected, true).base, Base::Ansi(1));
    assert_eq!(recipes.recipe(Role::Selected, true).lightness, 0.0);
    assert_eq!(
        recipes.recipe(Role::Selected, false),
        Recipes::default().recipe(Role::Selected, false)
    );
}

#[test]
fn scalars_replace_default_recipes() {
    // Partial recipe objects retain the default ANSI base.
    let recipes = merged(r##"{"colors":{"selected":{"foreground":{"lightness":0.1}}}}"##);
    assert_eq!(recipes.recipe(Role::Selected, true).base, Base::Ansi(0));
    assert_eq!(recipes.recipe(Role::Selected, true).lightness, 0.1);
    // Replacement keeps the sibling channel at its default.
    let recipes = merged(r##"{"colors":{"selected":{"foreground":"#111111"}}}"##);
    assert_eq!(
        recipes.recipe(Role::Selected, true).base,
        Base::Rgb([17, 17, 17])
    );
    assert_eq!(
        recipes.recipe(Role::Selected, false),
        Recipes::default().recipe(Role::Selected, false)
    );
}

fn assert_embedded_defaults(recipes: &Recipes) {
    let export: serde_json::Value =
        serde_json::from_str(include_str!("colors.json")).expect("colors.json must parse");
    let defaults = Recipes::default();
    for key in export["colors"].as_object().unwrap().keys() {
        let role: Role = serde_json::from_value(serde_json::Value::String(key.clone())).unwrap();
        for foreground in [true, false] {
            assert_eq!(
                recipes.recipe(role, foreground),
                defaults.recipe(role, foreground),
                "{key}"
            );
        }
    }
}

#[test]
fn load_missing_file_uses_embedded_defaults() {
    let directory = tempfile::tempdir().expect("tempdir");
    let missing = directory.path().join("theme.json");
    assert!(!missing.exists());
    let recipes = Recipes::load(&missing).expect("a missing theme is not an error");
    assert_embedded_defaults(&recipes);
}

#[test]
fn load_reads_overrides_from_disk() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("theme.json");
    std::fs::write(
        &path,
        r##"{"colors":{"accent":{"foreground":"#00ff00"},"user":{"background":{"lightness":0.5}}}}"##,
    )
    .expect("write");
    let recipes = Recipes::load(&path).expect("theme loads");
    assert_eq!(
        recipes.recipe(Role::Accent, true).base,
        Base::Rgb([0, 255, 0])
    );
    let background = recipes.recipe(Role::User, false);
    assert_eq!(background.base, Base::Background);
    assert_eq!(background.lightness, 0.5);
    // Untouched roles keep the embedded defaults.
    let defaults = Recipes::default();
    assert_eq!(
        recipes.recipe(Role::Warning, true),
        defaults.recipe(Role::Warning, true)
    );
    assert_eq!(
        recipes.recipe(Role::User, true),
        defaults.recipe(Role::User, true)
    );
}

#[test]
fn load_invalid_file_reports_path_context() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("theme.json");
    std::fs::write(&path, r##"{"colors":{"user":{"foreground":"#bad"}}}"##).expect("write");
    let error = Recipes::load(&path).err().expect("invalid theme must fail");
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    let message = error.to_string();
    assert!(
        message.contains(&path.display().to_string()),
        "{message} lacks path context"
    );
    std::fs::write(&path, r##"["weighted-rgb-lightness-v1", {}]"##).expect("write");
    let error = Recipes::load(&path)
        .err()
        .expect("array-shaped theme must fail without panicking");
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert!(error.to_string().contains(&path.display().to_string()));
    std::fs::write(&path, "{not json").expect("write");
    let error = Recipes::load(&path).err().expect("invalid json must fail");
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    let message = error.to_string();
    assert!(
        message.contains(&path.display().to_string()),
        "{message} lacks path context"
    );
    // Unreadable paths keep their context as well.
    let error = Recipes::load(directory.path())
        .err()
        .expect("a directory must fail");
    assert_ne!(error.kind(), ErrorKind::NotFound);
    assert!(
        error
            .to_string()
            .contains(&directory.path().display().to_string())
    );
}
