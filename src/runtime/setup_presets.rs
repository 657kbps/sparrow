//! Supported provider choices come from Rig's registry, not a second endpoint catalog.
use rig_core::providers::{
    openai::Route,
    registry::{Format, ProviderConfig, ProviderId},
};

pub(super) struct Preset {
    pub label: String,
    pub name: String,
    pub rig_provider: String,
    pub base_url: String,
    pub api: String,
    pub key_env: String,
}

pub(super) fn all() -> Vec<Preset> {
    let mut presets = vec![Preset {
        label: "custom".into(),
        name: String::new(),
        rig_provider: "openai".into(),
        base_url: String::new(),
        api: "openai-completions".into(),
        key_env: "SPARROW_API_KEY".into(),
    }];
    presets.extend(
        ProviderId::all()
            .filter(|id| id.format() == Some(Format::OpenAi) && id.vendor() != "chatgpt")
            .map(|id| {
                let ProviderConfig::OpenAi(config) =
                    id.config("").expect("Registered Rig provider has a preset")
                else {
                    unreachable!("Only OpenAI-format providers are listed")
                };
                let api = if config.dialect.quirks.completion_route == Route::Responses {
                    "openai-responses"
                } else {
                    "openai-completions"
                };
                Preset {
                    label: id.vendor().into(),
                    name: id.vendor().into(),
                    rig_provider: id.vendor().into(),
                    base_url: config.base_url,
                    api: api.into(),
                    key_env: id.api_key_env().unwrap_or("SPARROW_API_KEY").into(),
                }
            }),
    );
    presets
}

/// Lists and model choices share bounded, viewport-sized page navigation.
pub(super) fn navigate(
    key: crossterm::event::KeyCode,
    selected: &mut usize,
    len: usize,
    page: usize,
) {
    use crossterm::event::KeyCode;
    if len == 0 {
        return;
    }
    *selected = (*selected).min(len - 1);
    match key {
        KeyCode::Up => *selected = (*selected + len - 1) % len,
        KeyCode::Down => *selected = (*selected + 1) % len,
        KeyCode::PageUp => *selected = selected.saturating_sub(page.max(1)),
        KeyCode::PageDown => *selected = selected.saturating_add(page.max(1)).min(len - 1),
        KeyCode::Home => *selected = 0,
        KeyCode::End => *selected = len - 1,
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyCode;

    #[test]
    fn only_supported_providers_are_listed_with_short_labels_and_sdk_defaults() {
        let presets = all();
        let ids = ProviderId::all()
            .filter(|id| id.format() == Some(Format::OpenAi) && id.vendor() != "chatgpt")
            .collect::<Vec<_>>();
        assert_eq!(presets[0].label, "custom");
        assert_eq!(presets.len(), ids.len() + 1);
        for (preset, id) in presets[1..].iter().zip(ids) {
            assert_eq!(preset.label, id.vendor());
            assert!(!preset.label.contains('/'));
            assert!(!preset.label.contains('·'));
            assert_eq!(preset.rig_provider, id.vendor());
            assert_eq!(preset.base_url, id.config("").unwrap().base_url());
            assert_eq!(preset.key_env, id.api_key_env().unwrap());
            crate::core::provider_registry::validate(Some(&preset.rig_provider), &preset.api)
                .unwrap();
        }
        assert!(presets.iter().any(|p| p.name == "deepseek"));
        assert!(!presets.iter().any(|p| p.name == "chatgpt"));
        assert!(
            !presets
                .iter()
                .any(|p| p.name == "anthropic" || p.name == "gemini")
        );
    }

    #[test]
    fn pages_wrap_and_jump_without_exceeding_list_bounds() {
        let mut selected = 0;
        navigate(KeyCode::PageDown, &mut selected, 30, 8);
        assert_eq!(selected, 8);
        navigate(KeyCode::End, &mut selected, 30, 8);
        assert_eq!(selected, 29);
        navigate(KeyCode::PageUp, &mut selected, 30, 8);
        assert_eq!(selected, 21);
        navigate(KeyCode::Down, &mut selected, 30, 100);
        navigate(KeyCode::Home, &mut selected, 30, 8);
        navigate(KeyCode::Up, &mut selected, 30, 8);
        assert_eq!(selected, 29);
        navigate(KeyCode::PageDown, &mut selected, 30, 100);
        assert_eq!(selected, 29);
    }
}
