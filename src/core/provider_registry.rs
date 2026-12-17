//! Shared Rig provider registry integration.
//!
//! Maps Sparrow API protocols and provider dialects to concrete Rig OpenAI and
//! Anthropic configurations, validating compatibility and rejecting unsupported
//! protocols (Gemini, ChatGPT subscription) and conflicting combinations.

use anyhow::{Result, bail, ensure};
use rig_core::providers::openai::Route;
use rig_core::providers::registry::{Format, ProviderConfig, ProviderId};

/// Supported Sparrow wire protocols.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Protocol {
    OpenAiCompletions,
    OpenAiResponses,
    AnthropicMessages,
}

impl Protocol {
    pub(crate) const ALL: [Self; 3] = [
        Self::OpenAiCompletions,
        Self::OpenAiResponses,
        Self::AnthropicMessages,
    ];

    pub(crate) fn parse(api: &str) -> Result<Self> {
        match api {
            "openai-completions" => Ok(Self::OpenAiCompletions),
            "openai-responses" => Ok(Self::OpenAiResponses),
            "anthropic-messages" => Ok(Self::AnthropicMessages),
            _ => bail!("Unsupported provider API"),
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiCompletions => "openai-completions",
            Self::OpenAiResponses => "openai-responses",
            Self::AnthropicMessages => "anthropic-messages",
        }
    }

    pub(crate) const fn format(self) -> Format {
        match self {
            Self::OpenAiCompletions | Self::OpenAiResponses => Format::OpenAi,
            Self::AnthropicMessages => Format::Anthropic,
        }
    }
}

impl std::fmt::Display for Protocol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

fn normalize_vendor(raw: &str) -> &str {
    match raw {
        "xiaomi" => "xiaomimimo",
        "azure" => "azure.openai",
        other => other,
    }
}

/// Resolve the default dialect name when `dialect` is omitted in `models.json`.
pub(crate) fn default_dialect(provider_name: &str, protocol: Protocol) -> &str {
    let candidate = normalize_vendor(provider_name);
    if candidate != "chatgpt" && ProviderId::new(candidate, protocol.format()).is_some() {
        return candidate;
    }
    match protocol {
        Protocol::OpenAiCompletions | Protocol::OpenAiResponses => "openai",
        Protocol::AnthropicMessages => "anthropic",
    }
}

/// Resolve a dialect string for a given [`Protocol`] to a registered [`ProviderId`].
///
/// Accepts bare vendor names (including aliases `xiaomi` and `azure`, and
/// dual-protocol vendors such as `zai`, `minimax`, `moonshot`, `xiaomimimo`),
/// or canonical `vendor/openai` and `vendor/anthropic` identifiers.
///
/// Native Gemini, the ChatGPT subscription dialect, cross-protocol mismatches,
/// and unknown dialects are rejected.
pub(crate) fn resolve(kind: &str, protocol: Protocol) -> Result<ProviderId> {
    let mut parts = kind.split('/');
    let raw_vendor = parts.next().filter(|s| !s.is_empty());
    let raw_format = parts.next();
    if parts.next().is_some() || raw_format.is_some_and(str::is_empty) {
        bail!("Unsupported provider dialect `{kind}`");
    }
    let Some(raw_vendor) = raw_vendor else {
        bail!("Unsupported provider dialect `{kind}`");
    };

    let vendor = normalize_vendor(raw_vendor);
    if vendor == "chatgpt" {
        bail!(
            "Unsupported provider dialect `{kind}`: ChatGPT subscription responses are not supported"
        );
    }

    match raw_format {
        Some("openai") => {
            let id = ProviderId::new(vendor, Format::OpenAi)
                .ok_or_else(|| anyhow::anyhow!("Unsupported provider dialect `{kind}`"))?;
            ensure!(
                protocol.format() == Format::OpenAi,
                "Provider dialect `{kind}` requires an OpenAI API (openai-completions or openai-responses)"
            );
            Ok(id)
        }
        Some("anthropic") => {
            let id = ProviderId::new(vendor, Format::Anthropic)
                .ok_or_else(|| anyhow::anyhow!("Unsupported provider dialect `{kind}`"))?;
            ensure!(
                protocol == Protocol::AnthropicMessages,
                "Provider dialect `{kind}` requires anthropic-messages"
            );
            Ok(id)
        }
        Some("gemini") => {
            bail!("Unsupported provider dialect `{kind}`: native Gemini protocol is not supported")
        }
        Some(other) => {
            bail!("Unsupported provider dialect `{kind}`: unsupported protocol family `{other}`")
        }
        None => {
            if let Some(id) = ProviderId::new(vendor, protocol.format()) {
                return Ok(id);
            }
            match protocol.format() {
                Format::Anthropic if ProviderId::new(vendor, Format::OpenAi).is_some() => {
                    bail!("Provider dialect `{kind}` does not support anthropic-messages");
                }
                Format::OpenAi
                    if vendor == "anthropic"
                        || ProviderId::new(vendor, Format::Anthropic).is_some() =>
                {
                    bail!("Provider dialect `{kind}` requires anthropic-messages");
                }
                _ => {}
            }
            if vendor == "gemini" || ProviderId::new(vendor, Format::Gemini).is_some() {
                bail!(
                    "Unsupported provider dialect `{kind}`: native Gemini protocol is not supported"
                );
            }
            bail!("Unsupported provider dialect `{kind}`")
        }
    }
}

/// Construct a [`ProviderConfig`] for a resolved dialect and [`Protocol`].
pub(crate) fn config(kind: &str, protocol: Protocol, key: &str) -> Result<ProviderConfig> {
    let id = resolve(kind, protocol)?;
    id.config(key)
        .ok_or_else(|| anyhow::anyhow!("Failed to construct configuration for `{}`", id))
}

/// Validate a dialect selection and its API protocol compatibility.
///
/// If `kind` is `None`, all supported Sparrow protocols are allowed.
/// If `kind` is `Some`, dialect resolution is verified against `api`,
/// unsupported protocols/dialects are rejected, and non-Responses OpenAI dialects
/// require `openai-completions`.
pub(crate) fn validate(kind: Option<&str>, api: &str) -> Result<()> {
    let protocol = Protocol::parse(api)?;

    let Some(kind) = kind else {
        return Ok(());
    };

    let id = resolve(kind, protocol)?;
    if protocol == Protocol::OpenAiResponses {
        let is_responses_dialect = id.vendor() == "openai" || {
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
            "Selected provider dialect requires openai-completions"
        );
    }

    Ok(())
}

/// Return all supported Sparrow protocols compatible with the given dialect.
pub(crate) fn supported_protocols(kind: Option<&str>) -> Vec<Protocol> {
    Protocol::ALL
        .into_iter()
        .filter(|protocol| validate(kind, protocol.as_str()).is_ok())
        .collect()
}

/// Return the SDK default base URL for `kind` under `protocol`.
pub(crate) fn default_base_url(kind: &str, protocol: Protocol) -> Option<String> {
    match config(kind, protocol, "").ok()? {
        ProviderConfig::OpenAi(cfg) => Some(cfg.base_url),
        ProviderConfig::Anthropic(cfg) => Some(cfg.base_url),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_all_sdk_openai_dialects_construct_correct_config() {
        let all_openai: Vec<ProviderId> = ProviderId::all()
            .filter(|id| id.format() == Some(Format::OpenAi) && id.vendor() != "chatgpt")
            .collect();
        assert!(
            !all_openai.is_empty(),
            "Expected registered OpenAI dialects in Rig"
        );

        for id in all_openai {
            let canonical = id.to_string();
            let vendor = id.vendor();
            let default_proto = match id.config("") {
                Some(ProviderConfig::OpenAi(cfg))
                    if cfg.dialect.quirks.completion_route == Route::Responses =>
                {
                    Protocol::OpenAiResponses
                }
                _ => Protocol::OpenAiCompletions,
            };

            let canonical_cfg = match config(&canonical, default_proto, "key-123")
                .unwrap_or_else(|e| panic!("failed for canonical {canonical}: {e}"))
            {
                ProviderConfig::OpenAi(cfg) => cfg,
                other => panic!("expected OpenAi config for {canonical}, got {other:?}"),
            };
            let bare_cfg = match config(vendor, default_proto, "key-123")
                .unwrap_or_else(|e| panic!("failed for bare vendor {vendor}: {e}"))
            {
                ProviderConfig::OpenAi(cfg) => cfg,
                other => panic!("expected OpenAi config for {vendor}, got {other:?}"),
            };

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
    fn test_all_sdk_anthropic_dialects_construct_correct_config() {
        let all_anthropic: Vec<ProviderId> = ProviderId::all()
            .filter(|id| id.format() == Some(Format::Anthropic))
            .collect();
        assert!(
            !all_anthropic.is_empty(),
            "Expected registered Anthropic dialects in Rig"
        );

        for id in all_anthropic {
            let canonical = id.to_string();
            let vendor = id.vendor();

            let canonical_cfg = match config(&canonical, Protocol::AnthropicMessages, "key-123")
                .unwrap_or_else(|e| panic!("failed for canonical {canonical}: {e}"))
            {
                ProviderConfig::Anthropic(cfg) => cfg,
                other => panic!("expected Anthropic config for {canonical}, got {other:?}"),
            };
            let bare_cfg = match config(vendor, Protocol::AnthropicMessages, "key-123")
                .unwrap_or_else(|e| panic!("failed for bare vendor {vendor}: {e}"))
            {
                ProviderConfig::Anthropic(cfg) => cfg,
                other => panic!("expected Anthropic config for {vendor}, got {other:?}"),
            };

            assert_eq!(canonical_cfg.dialect.name, vendor);
            assert_eq!(bare_cfg.dialect.name, vendor);
            assert_eq!(canonical_cfg.base_url, bare_cfg.base_url);
            assert!(validate(Some(vendor), "anthropic-messages").is_ok());
            assert!(validate(Some(&canonical), "anthropic-messages").is_ok());
        }
    }

    #[test]
    fn test_dual_protocol_and_default_dialects() {
        for vendor in ["zai", "minimax", "moonshot", "xiaomimimo", "xiaomi"] {
            assert_eq!(
                supported_protocols(Some(vendor)),
                vec![Protocol::OpenAiCompletions, Protocol::AnthropicMessages],
                "expected dual protocol support for {vendor}"
            );
            assert!(validate(Some(vendor), "openai-completions").is_ok());
            assert!(validate(Some(vendor), "anthropic-messages").is_ok());
            assert!(validate(Some(vendor), "openai-responses").is_err());

            let openai_cfg = config(vendor, Protocol::OpenAiCompletions, "k").unwrap();
            let anthropic_cfg = config(vendor, Protocol::AnthropicMessages, "k").unwrap();
            assert!(matches!(openai_cfg, ProviderConfig::OpenAi(_)));
            assert!(matches!(anthropic_cfg, ProviderConfig::Anthropic(_)));
        }

        // Qualified variants only allow their explicit format.
        assert!(validate(Some("zai/openai"), "openai-completions").is_ok());
        assert!(validate(Some("zai/openai"), "anthropic-messages").is_err());
        assert!(validate(Some("zai/anthropic"), "anthropic-messages").is_ok());
        assert!(validate(Some("zai/anthropic"), "openai-completions").is_err());

        // Default dialect inference when dialect is omitted.
        assert_eq!(
            default_dialect("custom", Protocol::AnthropicMessages),
            "anthropic"
        );
        assert_eq!(
            default_dialect("custom", Protocol::OpenAiCompletions),
            "openai"
        );
        assert_eq!(default_dialect("zai", Protocol::AnthropicMessages), "zai");
        assert_eq!(default_dialect("zai", Protocol::OpenAiCompletions), "zai");
        assert_eq!(
            default_dialect("xiaomi", Protocol::AnthropicMessages),
            "xiaomimimo"
        );
        assert_eq!(
            default_dialect("chatgpt", Protocol::OpenAiResponses),
            "openai"
        );
    }

    #[test]
    fn test_reject_unsupported_mismatched_and_unknown() {
        for (dialect, protocol) in [
            ("anthropic", Protocol::OpenAiCompletions),
            ("anthropic", Protocol::OpenAiResponses),
            ("anthropic/anthropic", Protocol::OpenAiCompletions),
            ("openai", Protocol::AnthropicMessages),
            ("deepseek", Protocol::AnthropicMessages),
            ("groq", Protocol::AnthropicMessages),
            ("gemini", Protocol::OpenAiCompletions),
            ("gemini", Protocol::AnthropicMessages),
            ("gemini/gemini", Protocol::AnthropicMessages),
            ("chatgpt", Protocol::OpenAiCompletions),
            ("chatgpt", Protocol::OpenAiResponses),
            ("chatgpt", Protocol::AnthropicMessages),
            ("chatgpt/openai", Protocol::OpenAiResponses),
        ] {
            assert!(
                config(dialect, protocol, "key").is_err(),
                "{dialect} + {protocol} should be rejected by config"
            );
            assert!(
                validate(Some(dialect), protocol.as_str()).is_err(),
                "{dialect} + {protocol} should be rejected by validate"
            );
        }

        for unknown in [
            "unknown",
            "unknown/openai",
            "unknown/anthropic",
            "nonexistent/format",
            "",
            "a/b/c",
            "foo/",
        ] {
            for protocol in Protocol::ALL {
                assert!(
                    config(unknown, protocol, "key").is_err(),
                    "unknown dialect {unknown} + {protocol} should be rejected"
                );
                assert!(
                    validate(Some(unknown), protocol.as_str()).is_err(),
                    "unknown dialect {unknown} + {protocol} should be rejected"
                );
            }
        }
    }

    #[test]
    fn test_legacy_aliases_and_api_compatibility() {
        // Legacy alias xiaomi
        let ProviderConfig::OpenAi(xiaomi_cfg) =
            config("xiaomi", Protocol::OpenAiCompletions, "key").unwrap()
        else {
            panic!("expected OpenAi config for xiaomi/openai");
        };
        assert_eq!(xiaomi_cfg.dialect.name, "xiaomimimo");
        assert!(validate(Some("xiaomi"), "openai-completions").is_ok());
        assert!(validate(Some("xiaomi"), "openai-responses").is_err());

        // Bare xiaomimimo
        assert!(validate(Some("xiaomimimo"), "openai-completions").is_ok());
        assert!(validate(Some("xiaomimimo"), "anthropic-messages").is_ok());
        assert!(validate(Some("xiaomimimo"), "openai-responses").is_err());

        // Bare deepseek
        assert!(validate(Some("deepseek"), "openai-completions").is_ok());
        assert!(validate(Some("deepseek"), "openai-responses").is_err());
        assert!(validate(Some("deepseek"), "anthropic-messages").is_err());

        // Bare openai
        assert!(validate(Some("openai"), "openai-completions").is_ok());
        assert!(validate(Some("openai"), "openai-responses").is_ok());
        assert!(validate(Some("openai"), "anthropic-messages").is_err());

        // Bare anthropic
        assert!(validate(Some("anthropic"), "anthropic-messages").is_ok());
        assert!(validate(Some("anthropic"), "openai-completions").is_err());
        assert!(validate(Some("anthropic"), "openai-responses").is_err());

        // None dialect allows all supported protocols
        assert!(validate(None, "openai-completions").is_ok());
        assert!(validate(None, "openai-responses").is_ok());
        assert!(validate(None, "anthropic-messages").is_ok());
        assert!(validate(None, "openai-codex-responses").is_err());
        assert!(validate(None, "invalid-api").is_err());
    }

    #[test]
    fn test_multiple_nonlegacy_sdk_providers() {
        // Groq
        let ProviderConfig::OpenAi(groq) =
            config("groq", Protocol::OpenAiCompletions, "test-key").unwrap()
        else {
            panic!("expected OpenAi config");
        };
        assert_eq!(groq.dialect.name, "groq");
        assert!(validate(Some("groq"), "openai-completions").is_ok());
        assert!(validate(Some("groq"), "openai-responses").is_err());
        assert!(validate(Some("groq/openai"), "openai-completions").is_ok());

        // Mistral
        let ProviderConfig::OpenAi(mistral) =
            config("mistral", Protocol::OpenAiCompletions, "test-key").unwrap()
        else {
            panic!("expected OpenAi config");
        };
        assert_eq!(mistral.dialect.name, "mistral");
        assert!(validate(Some("mistral"), "openai-completions").is_ok());
        assert!(validate(Some("mistral"), "openai-responses").is_err());

        // xAI: SDK default route is Responses, so both openai-responses and openai-completions are valid
        let ProviderConfig::OpenAi(xai) =
            config("xai", Protocol::OpenAiResponses, "test-key").unwrap()
        else {
            panic!("expected OpenAi config");
        };
        assert_eq!(xai.dialect.name, "xai");
        assert!(validate(Some("xai"), "openai-responses").is_ok());
        assert!(validate(Some("xai"), "openai-completions").is_ok());
        assert!(validate(Some("xai"), "openai-codex-responses").is_err());

        // Together
        let ProviderConfig::OpenAi(together) =
            config("together", Protocol::OpenAiCompletions, "test-key").unwrap()
        else {
            panic!("expected OpenAi config");
        };
        assert_eq!(together.dialect.name, "together");
        assert!(validate(Some("together"), "openai-completions").is_ok());

        // Ollama
        let ProviderConfig::OpenAi(ollama) =
            config("ollama", Protocol::OpenAiCompletions, "test-key").unwrap()
        else {
            panic!("expected OpenAi config");
        };
        assert_eq!(ollama.dialect.name, "ollama");
        assert!(validate(Some("ollama"), "openai-completions").is_ok());

        // Azure
        let ProviderConfig::OpenAi(azure) =
            config("azure", Protocol::OpenAiCompletions, "test-key").unwrap()
        else {
            panic!("expected OpenAi config");
        };
        assert_eq!(azure.dialect.name, "azure.openai");
        assert!(validate(Some("azure"), "openai-completions").is_ok());

        // OpenRouter
        let ProviderConfig::OpenAi(openrouter) =
            config("openrouter", Protocol::OpenAiCompletions, "test-key").unwrap()
        else {
            panic!("expected OpenAi config");
        };
        assert_eq!(openrouter.dialect.name, "openrouter");
        assert!(validate(Some("openrouter"), "openai-completions").is_ok());

        // Copilot
        let ProviderConfig::OpenAi(copilot) =
            config("copilot", Protocol::OpenAiCompletions, "test-key").unwrap()
        else {
            panic!("expected OpenAi config");
        };
        assert_eq!(copilot.dialect.name, "copilot");
        assert!(validate(Some("copilot"), "openai-completions").is_ok());
        assert!(validate(Some("copilot"), "openai-responses").is_ok());

        // Anthropic
        let ProviderConfig::Anthropic(anthropic) =
            config("anthropic", Protocol::AnthropicMessages, "test-key").unwrap()
        else {
            panic!("expected Anthropic config");
        };
        assert_eq!(anthropic.dialect.name, "anthropic");
        assert!(validate(Some("anthropic"), "anthropic-messages").is_ok());
    }
}
