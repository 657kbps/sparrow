use super::*;
#[test]
fn approved_recipe_uses_nearest_palette_fallback() {
    let mut palette = Palette {
        foreground: [255; 3],
        background: [29, 29, 32],
        truecolor: true,
        ..Palette::default()
    };
    palette.colors[1] = [192, 28, 40];
    palette.colors[2] = [46, 194, 126];
    palette.colors[4] = [30, 120, 228];
    assert_eq!(color(Role::Input, false, &palette), Color::Rgb(51, 51, 56));
    assert_eq!(color(Role::User, false, &palette), Color::Rgb(40, 40, 44));
    assert_eq!(
        color(Role::Tool, false, &palette),
        color(Role::Surface, false, &palette)
    );
    assert_eq!(color(Role::Tool, true, &palette), Color::Indexed(7));
    assert_eq!(color(Role::ToolName, true, &palette), Color::Indexed(7));
    assert_eq!(color(Role::ToolCommand, true, &palette), Color::Indexed(8));
    assert_eq!(color(Role::Thinking, true, &palette), Color::Indexed(7));
    assert_eq!(color(Role::Compaction, true, &palette), Color::Indexed(7));
    assert_eq!(
        color(Role::MarkdownHeading, true, &palette),
        Color::Indexed(12)
    );
    assert_eq!(
        color(Role::MarkdownInlineCode, true, &palette),
        Color::Indexed(2)
    );
    for (role, index) in [
        (Role::Code, 15),
        (Role::Keyword, 13),
        (Role::Function, 12),
        (Role::String, 2),
        (Role::Number, 15),
        (Role::Type, 3),
        (Role::Comment, 8),
    ] {
        assert_eq!(color(role, true, &palette), Color::Indexed(index));
        assert_eq!(role.recipe(true).lightness, 0.0);
        assert!(matches!(role.recipe(false).base, recipes::Base::Inherit));
        assert_eq!(role.recipe(false).lightness, 0.0);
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
    assert_eq!(palette.output([127; 3]), Color::Indexed(7));
    assert_eq!(color(Role::Path, true, &palette), Color::Indexed(7));
    assert_eq!(color(Role::Input, false, &palette), Color::Reset);
    assert_eq!(color(Role::User, false, &palette), Color::Reset);
}

#[test]
fn compiled_recipes_match_the_approved_export() {
    use recipes::Base;
    let export: serde_json::Value = serde_json::from_str(include_str!("colors.json")).unwrap();
    let roles = [
        (Role::Surface, "surface"),
        (Role::User, "user"),
        (Role::Assistant, "assistant"),
        (Role::Thinking, "thinking"),
        (Role::ThinkingBorder, "thinkingBorder"),
        (Role::Compaction, "compaction"),
        (Role::Tool, "tool"),
        (Role::ToolName, "toolName"),
        (Role::ToolCommand, "toolCommand"),
        (Role::Input, "input"),
        (Role::Context, "context"),
        (Role::ContextDetail, "contextDetail"),
        (Role::Model, "model"),
        (Role::Path, "path"),
        (Role::Notice, "notice"),
        (Role::MarkdownHeading, "markdownHeading"),
        (Role::MarkdownStrong, "markdownStrong"),
        (Role::MarkdownEmphasis, "markdownEmphasis"),
        (Role::MarkdownListMarker, "markdownListMarker"),
        (Role::MarkdownInlineCode, "markdownInlineCode"),
        (Role::MarkdownLink, "markdownLink"),
        (Role::MarkdownQuote, "markdownQuote"),
        (Role::MarkdownTableHeader, "markdownTableHeader"),
        (Role::MarkdownTableBorder, "markdownTableBorder"),
        (Role::MarkdownRule, "markdownRule"),
        (Role::MarkdownCodeFence, "markdownCodeFence"),
        (Role::Code, "code"),
        (Role::Keyword, "keyword"),
        (Role::Function, "function"),
        (Role::String, "string"),
        (Role::Number, "number"),
        (Role::Type, "type"),
        (Role::Comment, "comment"),
    ];
    assert_eq!(export["colors"].as_object().unwrap().len(), roles.len());
    for (role, id) in roles {
        for foreground in [true, false] {
            let recipe = role.recipe(foreground);
            let channel = if foreground {
                "foreground"
            } else {
                "background"
            };
            let value = &export["colors"][id][channel];
            let base = match recipe.base {
                Base::Foreground => "terminal.foreground".into(),
                Base::Background => "terminal.background".into(),
                Base::Inherit => "inherit".into(),
                Base::Ansi(index) => format!("ansi.{index}"),
            };
            assert_eq!(value["base"].as_str().unwrap(), base, "{id}.{channel}");
            assert_eq!(
                value["lightness"].as_f64().unwrap(),
                recipe.lightness,
                "{id}.{channel}"
            );
        }
    }
}
#[test]
fn markdown_overlays_preserve_inherited_channels() {
    assert_eq!(Theme::overlay(Role::MarkdownStrong), Style::default());
    assert_eq!(Theme::overlay(Role::MarkdownEmphasis), Style::default());
    assert_eq!(Theme::overlay(Role::MarkdownTableBorder), Style::default());
    assert_eq!(
        Theme::overlay(Role::MarkdownHeading),
        Style::default().fg(Color::Indexed(12))
    );
    assert_eq!(
        Theme::overlay(Role::MarkdownRule),
        Style::default().fg(Color::Reset)
    );
}

#[test]
fn lightness_handles_black_and_boundaries() {
    assert_eq!(palette::adjust([0; 3], 0.1), [25; 3]);
    assert_eq!(palette::adjust([29, 29, 32], -0.1), [26, 26, 28]);
    assert_eq!(palette::adjust([255, 0, 0], 1.0), [255, 0, 0]);
    assert_eq!(palette::adjust([29, 29, 32], 0.0), [29, 29, 32]);
}
