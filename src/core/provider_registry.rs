//! Shared Rig OpenAI-compatible provider registry integration.
//!
//! Maps catalog provider selections and legacy names to concrete Rig OpenAI
//! dialect configurations, validating routes and rejecting native protocols
//! (Anthropic, Gemini) and unsupported combinations.

use anyhow::{Result, bail, ensure};
use rig_core::providers::openai::{OpenAIConfig, Route};
use rig_core::providers::registry::{Format, ProviderConfig, ProviderId};

/// Resolve a provider dialect string to a registered OpenAI [`ProviderId`].
///
/// Accepts legacy bare names (`openai`, `deepseek`, `xiaomimimo`, `chatgpt`),
/// aliases `xiaomi` and `azure`, any SDK registered OpenAI dialect name (e.g. `groq`, `xai`, `mistral`),
/// or canonical `vendor/openai` identifiers.
///
/// Native protocols (Anthropic, Gemini) and unknown providers are rejected.
pub(crate) fn resolve(kind: &str) -> Result<ProviderId> {
    let kind = kind.trim();
    if kind.is_empty() {
        bail!("Unsupported Rig provider: dialect name cannot be empty");
    }

    let (raw_vendor, raw_format) = match kind.split_once('/') {
        Some((vendor, format)) => {
            if format.contains('/') || vendor.is_empty() || format.is_empty() {
                bail!("Unsupported Rig provider `{kind}`: malformed provider ID");
            }
            (vendor, Some(format))
        }
        None => (kind, None),
    };

    let vendor = match raw_vendor {
        "xiaomi" => "xiaomimimo",
        "azure" => "azure.openai",
        other => other,
    };

    match raw_format {
        Some("openai") => ProviderId::new(vendor, Format::OpenAi)
            .ok_or_else(|| anyhow::anyhow!("Unsupported Rig provider `{kind}`")),
        Some("anthropic") => {
            bail!("Unsupported Rig provider `{kind}`: native Anthropic protocol is not supported")
        }
        Some("gemini") => {
            bail!("Unsupported Rig provider `{kind}`: native Gemini protocol is not supported")
        }
        Some(other) => {
            bail!("Unsupported Rig provider `{kind}`: unsupported protocol family `{other}`")
        }
        None => {
            if let Some(id) = ProviderId::new(vendor, Format::OpenAi) {
                return Ok(id);
            }
            if vendor == "anthropic" || ProviderId::new(vendor, Format::Anthropic).is_some() {
                bail!(
                    "Unsupported Rig provider `{kind}`: native Anthropic protocol is not supported"
                );
            }
            if vendor == "gemini" || ProviderId::new(vendor, Format::Gemini).is_some() {
                bail!("Unsupported Rig provider `{kind}`: native Gemini protocol is not supported");
            }
            bail!("Unsupported Rig provider `{kind}`")
        }
    }
}

/// Construct an [`OpenAIConfig`] for a resolved dialect with the provided API key.
///
/// Resolves legacy bare names (`openai`, `deepseek`, `xiaomimimo`, `chatgpt`),
/// canonical `vendor/openai` identifiers, and any registered SDK OpenAI dialect.
pub(crate) fn config(kind: &str, key: &str) -> Result<OpenAIConfig> {
    let id = resolve(kind)?;
    let provider_config = id
        .config(key)
        .ok_or_else(|| anyhow::anyhow!("Failed to construct configuration for `{}`", id))?;
    match provider_config {
        ProviderConfig::OpenAi(cfg) => Ok(cfg),
        _ => bail!("Expected OpenAI configuration family for `{}`", id),
    }
}

/// Validate a dialect selection and its API route compatibility.
///
/// If `kind` is `None`, legacy behavior is preserved (all supported Sparrow APIs allowed).
/// If `kind` is `Some`, dialect resolution is verified, native protocols and unknown
/// dialects are rejected, ChatGPT is restricted to `openai-codex-responses`, and non-OpenAI
/// dialects require `openai-completions` unless their SDK default or model-specific
/// routing supports Responses (e.g. xAI and Copilot).
pub(crate) fn validate(kind: Option<&str>, api: &str) -> Result<()> {
    ensure!(
        matches!(
            api,
            "openai-completions" | "openai-responses" | "openai-codex-responses"
        ),
        "Unsupported provider API"
    );

    let Some(kind) = kind else {
        return Ok(());
    };

    let id = resolve(kind)?;
    let vendor = id.vendor();

    if vendor == "chatgpt" {
        ensure!(
            api == "openai-codex-responses",
            "ChatGPT requires openai-codex-responses"
        );
    } else {
        ensure!(
            api != "openai-codex-responses",
            "Subscription API requires Rig ChatGPT"
        );
    }

    if api == "openai-responses" {
        let is_responses_dialect = vendor == "openai" || {
            if let Some(ProviderConfig::OpenAi(cfg)) = id.config("") {
                cfg.dialect.quirks.completion_route == Route::Responses
                    || cfg
                        .dialect
                        .quirks
                        .hooks
                        .is_some_and(|hooks| hooks.model_route.is_some())
            } else {
                false
            }
        };
        ensure!(
            is_responses_dialect,
            "Selected Rig provider requires openai-completions"
        );
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_all_sdk_openai_dialects_construct_correct_config() {
        let all_openai: Vec<ProviderId> = ProviderId::all()
            .filter(|id| id.format() == Some(Format::OpenAi))
            .collect();
        assert!(
            !all_openai.is_empty(),
            "Expected registered OpenAI dialects in Rig"
        );

        for id in all_openai {
            let canonical = id.to_string();
            let vendor = id.vendor();

            let canonical_cfg = config(&canonical, "key-123")
                .unwrap_or_else(|e| panic!("failed for canonical {canonical}: {e}"));
            let bare_cfg = config(vendor, "key-123")
                .unwrap_or_else(|e| panic!("failed for bare vendor {vendor}: {e}"));

            assert_eq!(canonical_cfg.dialect.name, vendor);
            assert_eq!(bare_cfg.dialect.name, vendor);
            assert_eq!(canonical_cfg.base_url, bare_cfg.base_url);

            if let Some(ProviderConfig::OpenAi(expected)) = id.config("key-123") {
                assert_eq!(canonical_cfg.base_url, expected.base_url);
                assert_eq!(bare_cfg.base_url, expected.base_url);
                assert_eq!(canonical_cfg.dialect.name, expected.dialect.name);
            }
        }
    }

    #[test]
    fn test_reject_native_and_unknown() {
        for native in [
            "anthropic",
            "anthropic/anthropic",
            "gemini",
            "gemini/gemini",
        ] {
            assert!(
                config(native, "key").is_err(),
                "native dialect {native} should be rejected by config"
            );
            assert!(
                validate(Some(native), "openai-completions").is_err(),
                "native dialect {native} should be rejected by validate"
            );
        }

        for unknown in [
            "unknown",
            "unknown/openai",
            "nonexistent/format",
            "",
            "a/b/c",
            "foo/",
        ] {
            assert!(
                config(unknown, "key").is_err(),
                "unknown dialect {unknown} should be rejected by config"
            );
            assert!(
                validate(Some(unknown), "openai-completions").is_err(),
                "unknown dialect {unknown} should be rejected by validate"
            );
        }
    }

    #[test]
    fn test_legacy_aliases_and_api_compatibility() {
        // Legacy alias xiaomi
        let xiaomi_cfg = config("xiaomi", "key").unwrap();
        assert_eq!(xiaomi_cfg.dialect.name, "xiaomimimo");
        assert!(validate(Some("xiaomi"), "openai-completions").is_ok());
        assert!(validate(Some("xiaomi"), "openai-responses").is_err());
        assert!(validate(Some("xiaomi"), "openai-codex-responses").is_err());

        // Bare xiaomimimo
        assert!(validate(Some("xiaomimimo"), "openai-completions").is_ok());
        assert!(validate(Some("xiaomimimo"), "openai-responses").is_err());
        assert!(validate(Some("xiaomimimo"), "openai-codex-responses").is_err());

        // Bare deepseek
        assert!(validate(Some("deepseek"), "openai-completions").is_ok());
        assert!(validate(Some("deepseek"), "openai-responses").is_err());
        assert!(validate(Some("deepseek"), "openai-codex-responses").is_err());

        // Bare chatgpt
        assert!(validate(Some("chatgpt"), "openai-codex-responses").is_ok());
        assert!(validate(Some("chatgpt"), "openai-completions").is_err());
        assert!(validate(Some("chatgpt"), "openai-responses").is_err());

        // Bare openai
        assert!(validate(Some("openai"), "openai-completions").is_ok());
        assert!(validate(Some("openai"), "openai-responses").is_ok());
        assert!(validate(Some("openai"), "openai-codex-responses").is_err());

        // None dialect preserves old behavior
        assert!(validate(None, "openai-completions").is_ok());
        assert!(validate(None, "openai-responses").is_ok());
        assert!(validate(None, "openai-codex-responses").is_ok());
        assert!(validate(None, "invalid-api").is_err());
    }

    #[test]
    fn test_multiple_nonlegacy_sdk_providers() {
        // Groq
        let groq = config("groq", "test-key").unwrap();
        assert_eq!(groq.dialect.name, "groq");
        assert!(validate(Some("groq"), "openai-completions").is_ok());
        assert!(validate(Some("groq"), "openai-responses").is_err());
        assert!(validate(Some("groq/openai"), "openai-completions").is_ok());

        // Mistral
        let mistral = config("mistral", "test-key").unwrap();
        assert_eq!(mistral.dialect.name, "mistral");
        assert!(validate(Some("mistral"), "openai-completions").is_ok());
        assert!(validate(Some("mistral"), "openai-responses").is_err());

        // xAI: SDK default route is Responses, so both openai-responses and openai-completions are valid
        let xai = config("xai", "test-key").unwrap();
        assert_eq!(xai.dialect.name, "xai");
        assert!(validate(Some("xai"), "openai-responses").is_ok());
        assert!(validate(Some("xai"), "openai-completions").is_ok());
        assert!(validate(Some("xai"), "openai-codex-responses").is_err());

        // Together
        let together = config("together", "test-key").unwrap();
        assert_eq!(together.dialect.name, "together");
        assert!(validate(Some("together"), "openai-completions").is_ok());

        // Ollama
        let ollama = config("ollama", "test-key").unwrap();
        assert_eq!(ollama.dialect.name, "ollama");
        assert!(validate(Some("ollama"), "openai-completions").is_ok());

        // Azure
        let azure = config("azure", "test-key").unwrap();
        assert_eq!(azure.dialect.name, "azure.openai");
        assert!(validate(Some("azure"), "openai-completions").is_ok());

        // OpenRouter
        let openrouter = config("openrouter", "test-key").unwrap();
        assert_eq!(openrouter.dialect.name, "openrouter");
        assert!(validate(Some("openrouter"), "openai-completions").is_ok());

        // Copilot
        let copilot = config("copilot", "test-key").unwrap();
        assert_eq!(copilot.dialect.name, "copilot");
        assert!(validate(Some("copilot"), "openai-completions").is_ok());
        assert!(validate(Some("copilot"), "openai-responses").is_ok());
    }
}
