use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Config {
    pub default_provider: String,
    pub default_model: String,
    pub default_thinking_level: String,
    pub auxiliary_model: Option<String>,
    pub model_thinking_levels: BTreeMap<String, String>,
    pub agent: AgentConfig,
    pub images: ImagesConfig,
    pub tool_grammars: BTreeMap<String, super::registry::Grammar>,
    pub compaction: CompactionConfig,
    pub permission: Value,
    pub permission_timeout_ms: u64,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            default_provider: "deepseek".into(),
            default_model: "deepseek-flash".into(),
            default_thinking_level: "off".into(),
            auxiliary_model: None,
            model_thinking_levels: BTreeMap::from([(
                "openai-responses/gpt-5".into(),
                "minimal".into(),
            )]),
            agent: AgentConfig::default(),
            images: ImagesConfig::default(),
            tool_grammars: BTreeMap::new(),
            compaction: CompactionConfig::default(),
            permission: json!({"*":"ask"}),
            permission_timeout_ms: 180_000,
        }
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct ImagesConfig {
    pub auto_resize: bool,
}
impl Default for ImagesConfig {
    fn default() -> Self {
        Self { auto_resize: true }
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentConfig {
    pub request_timeout_ms: u64,
    pub stream_idle_timeout_ms: u64,
}
impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            request_timeout_ms: 120_000,
            stream_idle_timeout_ms: 300_000,
        }
    }
}
impl AgentConfig {
    pub fn timeouts(&self) -> Timeouts {
        Timeouts {
            response: Duration::from_millis(self.request_timeout_ms),
            idle: (self.stream_idle_timeout_ms > 0)
                .then(|| Duration::from_millis(self.stream_idle_timeout_ms)),
        }
    }
}
/// Deadlines for one provider request. `response` bounds connecting and receiving
/// response headers; `idle` aborts a response body that stops producing data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeouts {
    pub response: Duration,
    pub idle: Option<Duration>,
}
impl Timeouts {
    /// A response deadline without a body idle timeout.
    #[cfg(test)]
    pub fn new(response: Duration) -> Self {
        Self {
            response,
            idle: None,
        }
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CompactionConfig {
    pub enabled: bool,
    pub reserve_tokens: u64,
    pub keep_recent_tokens: u64,
}
impl Default for CompactionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            reserve_tokens: 16384,
            keep_recent_tokens: 20000,
        }
    }
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Compat {
    pub supports_store: Option<bool>,
    pub supports_developer_role: Option<bool>,
    pub supports_reasoning_effort: Option<bool>,
    pub supports_usage_in_streaming: Option<bool>,
    pub requires_reasoning_content_on_assistant_messages: Option<bool>,
    pub max_tokens_field: Option<String>,
    pub thinking_format: Option<String>,
    #[serde(rename = "supportsOpenAIGrammarTools")]
    pub supports_open_ai_grammar_tools: Option<bool>,
    pub supports_additional_tools: Option<bool>,
    pub supports_tool_search: Option<bool>,
    pub supports_mid_convo_system_messages: Option<bool>,
}
impl Compat {
    pub fn merged(&self, model: &Self) -> Self {
        Self {
            supports_store: model.supports_store.or(self.supports_store),
            supports_developer_role: model
                .supports_developer_role
                .or(self.supports_developer_role),
            supports_reasoning_effort: model
                .supports_reasoning_effort
                .or(self.supports_reasoning_effort),
            supports_usage_in_streaming: model
                .supports_usage_in_streaming
                .or(self.supports_usage_in_streaming),
            requires_reasoning_content_on_assistant_messages: model
                .requires_reasoning_content_on_assistant_messages
                .or(self.requires_reasoning_content_on_assistant_messages),
            max_tokens_field: model
                .max_tokens_field
                .clone()
                .or_else(|| self.max_tokens_field.clone()),
            thinking_format: model
                .thinking_format
                .clone()
                .or_else(|| self.thinking_format.clone()),
            supports_open_ai_grammar_tools: model
                .supports_open_ai_grammar_tools
                .or(self.supports_open_ai_grammar_tools),
            supports_additional_tools: model
                .supports_additional_tools
                .or(self.supports_additional_tools),
            supports_tool_search: model.supports_tool_search.or(self.supports_tool_search),
            supports_mid_convo_system_messages: model
                .supports_mid_convo_system_messages
                .or(self.supports_mid_convo_system_messages),
        }
    }
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InputLimits {
    pub images: Option<ImageLimits>,
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageLimits {
    pub resize: Option<ImageResize>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct ImageResize {
    pub max_width: u32,
    pub max_height: u32,
    // Limit on the base64-encoded payload, not the decoded file.
    pub max_bytes: usize,
    pub jpeg_quality: u8,
}
impl Default for ImageResize {
    fn default() -> Self {
        Self {
            max_width: 2000,
            max_height: 2000,
            max_bytes: 4_718_592,
            jpeg_quality: 80,
        }
    }
}
impl ImageResize {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.max_width > 0 && self.max_height > 0 && self.max_bytes > 0,
            "Invalid image resize limits"
        );
        ensure!(
            (1..=100).contains(&self.jpeg_quality),
            "Invalid image jpegQuality"
        );
        Ok(())
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    pub id: String,
    pub name: String,
    pub reasoning: bool,
    pub context_window: u64,
    pub max_tokens: u64,
    #[serde(default = "text_input")]
    pub input: Vec<String>,
    #[serde(default)]
    pub thinking_level_map: BTreeMap<String, String>,
    #[serde(default)]
    pub compat: Compat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_limits: Option<InputLimits>,
}
fn text_input() -> Vec<String> {
    vec!["text".into()]
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Provider {
    pub api: String,
    pub base_url: String,
    pub api_key: Option<String>,
    #[serde(default)]
    pub compat: Compat,
    pub models: Vec<Model>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Models {
    pub providers: BTreeMap<String, Provider>,
}
#[derive(Clone, Debug)]
pub struct Selection {
    pub provider: String,
    pub model: Model,
    pub thinking: String,
}
impl Models {
    pub fn find(&self, provider: &str, model: &str) -> Option<&Model> {
        self.providers
            .get(provider)?
            .models
            .iter()
            .find(|m| m.id == model)
    }
    pub fn select(
        &self,
        config: &Config,
        provider: &str,
        model: &str,
        thinking: Option<&str>,
    ) -> Result<Selection> {
        let model = self
            .find(provider, model)
            .context("Configured model does not exist")?
            .clone();
        let levels = model.levels();
        let requested = thinking
            .or_else(|| {
                config
                    .model_thinking_levels
                    .get(&format!("{provider}/{}", model.id))
                    .map(String::as_str)
            })
            .unwrap_or(&config.default_thinking_level);
        let configured = config
            .model_thinking_levels
            .get(&format!("{provider}/{}", model.id));
        let thinking = levels
            .iter()
            .find(|v| v.as_str() == requested)
            .or_else(|| configured.and_then(|default| levels.iter().find(|v| *v == default)))
            .or_else(|| levels.iter().find(|v| *v == &config.default_thinking_level))
            .or_else(|| levels.iter().find(|v| model.effort(v) == "off"))
            .unwrap_or(&levels[0])
            .clone();
        Ok(Selection {
            provider: provider.into(),
            model,
            thinking,
        })
    }
    pub fn auxiliary_selection(&self, config: &Config) -> Result<Option<Selection>> {
        let Some((provider, model, thinking)) = auxiliary_reference(config)? else {
            return Ok(None);
        };
        let model = self
            .find(provider, model)
            .context("Auxiliary model does not exist")?
            .clone();
        // Never inherit the conversational model's defaults or per-model thinking overrides.
        ensure!(
            thinking == "off" || model.levels().iter().any(|level| level == thinking),
            "Invalid auxiliaryModel thinking level"
        );
        Ok(Some(Selection {
            provider: provider.into(),
            model,
            thinking: thinking.into(),
        }))
    }
    pub fn fallback_selection(
        &self,
        config: &Config,
        current: Option<&Selection>,
    ) -> Result<Selection> {
        if let Some(current) = current
            && self.find(&current.provider, &current.model.id).is_some()
        {
            return self.select(
                config,
                &current.provider,
                &current.model.id,
                Some(&current.thinking),
            );
        }
        if self
            .find(&config.default_provider, &config.default_model)
            .is_some()
        {
            return self.default_selection(config);
        }
        let (provider, model) = self
            .providers
            .get(&config.default_provider)
            .and_then(|p| {
                p.models
                    .first()
                    .map(|model| (config.default_provider.as_str(), model))
            })
            .or_else(|| {
                self.providers
                    .iter()
                    .find_map(|(name, p)| p.models.first().map(|m| (name.as_str(), m)))
            })
            .context("No available models")?;
        self.select(config, provider, &model.id, None)
    }
    pub fn default_selection(&self, config: &Config) -> Result<Selection> {
        self.select(
            config,
            &config.default_provider,
            &config.default_model,
            None,
        )
    }
}
impl Model {
    pub fn levels(&self) -> Vec<String> {
        if !self.thinking_level_map.is_empty() {
            let levels: Vec<_> = self
                .thinking_level_map
                .iter()
                .filter(|(_, v)| self.reasoning || v.as_str() == "off")
                .map(|(k, _)| k.clone())
                .collect();
            if !levels.is_empty() {
                return levels;
            }
        }
        if self.reasoning {
            ["off", "minimal", "low", "medium", "high", "xhigh", "max"]
                .into_iter()
                .map(String::from)
                .collect()
        } else {
            vec!["off".into()]
        }
    }
    pub fn effort<'a>(&'a self, thinking: &'a str) -> &'a str {
        self.thinking_level_map
            .get(thinking)
            .map(String::as_str)
            .unwrap_or(thinking)
    }
}
fn auxiliary_reference(config: &Config) -> Result<Option<(&str, &str, &str)>> {
    let Some(reference) = config
        .auxiliary_model
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    else {
        return Ok(None);
    };
    let parts: Vec<_> = reference.split('/').collect();
    ensure!(
        (2..=3).contains(&parts.len()) && parts.iter().all(|v| !v.is_empty() && *v == v.trim()),
        "auxiliaryModel must be provider/model or provider/model/thinkingLevel"
    );
    Ok(Some((
        parts[0],
        parts[1],
        parts.get(2).copied().unwrap_or("off"),
    )))
}

pub fn credential(reference: Option<&str>) -> Result<Option<String>> {
    let Some(reference) = reference else {
        return Ok(None);
    };
    ensure!(
        !reference.starts_with('!'),
        "API key commands are not supported"
    );
    let key = if let Some(name) = reference.strip_prefix('$') {
        let name = name
            .strip_prefix('{')
            .and_then(|s| s.strip_suffix('}'))
            .unwrap_or(name);
        ensure!(
            !name.is_empty()
                && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
            "Invalid API key environment reference"
        );
        std::env::var(name)
            .with_context(|| format!("Missing API key environment variable {name}"))?
    } else {
        reference.to_owned()
    };
    ensure!(!key.trim().is_empty(), "API key is empty");
    crate::logging::register_secret(&key);
    Ok(Some(key))
}
pub fn home() -> Result<PathBuf> {
    dirs::home_dir().context("Cannot determine home directory")
}

pub async fn load(home: &Path) -> Result<(Config, Models)> {
    load_documents(home, false).await
}

pub async fn reload(home: &Path) -> Result<(Config, Models)> {
    load_documents(home, true).await
}

async fn load_documents(home: &Path, reload: bool) -> Result<(Config, Models)> {
    let directory = home.join(".config/sparrow");
    if !reload {
        let mut builder = tokio::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        builder.mode(0o700);
        builder.create(&directory).await?;
    }
    let mut config: Config =
        document(&directory.join("config.json"), &Config::default(), !reload).await?;
    let defaults: Models = serde_json::from_str(include_str!("../../assets/models.example.json"))?;
    let models: Models = document(&directory.join("models.json"), &defaults, !reload).await?;
    ensure!(
        (1..=600_000).contains(&config.agent.request_timeout_ms),
        "Invalid requestTimeoutMs"
    );
    ensure!(
        config.agent.stream_idle_timeout_ms <= 3_600_000,
        "Invalid streamIdleTimeoutMs"
    );
    ensure!(
        config.permission_timeout_ms > 0,
        "Invalid permissionTimeoutMs"
    );
    crate::core::permissions::validate(&config.permission)?;
    super::registry::configured(super::tools::definitions(), &config)?;
    for provider in models.providers.values() {
        ensure!(
            super::model::supported_api(&provider.api),
            "Unsupported provider API"
        );
        let url = reqwest::Url::parse(&provider.base_url).context("Invalid provider URL")?;
        ensure!(
            matches!(url.scheme(), "http" | "https"),
            "Invalid provider URL scheme"
        );

        let mut ids = std::collections::HashSet::new();
        for model in &provider.models {
            ensure!(
                !model.id.is_empty() && !model.name.is_empty() && ids.insert(&model.id),
                "Invalid or duplicate model ID"
            );
            ensure!(
                model.max_tokens > 0 && model.max_tokens <= model.context_window,
                "Invalid model token limits"
            );
            ensure!(
                model.input.iter().any(|v| v == "text"),
                "Model must accept text"
            );
            if let Some(resize) = model
                .input_limits
                .as_ref()
                .and_then(|limits| limits.images.as_ref())
                .and_then(|images| images.resize.as_ref())
            {
                resize.validate()?;
            }
            let compat = provider.compat.merged(&model.compat);
            ensure!(
                compat.max_tokens_field.as_deref().is_none_or(|v| [
                    "max_tokens",
                    "max_completion_tokens"
                ]
                .contains(&v)),
                "Invalid maxTokensField"
            );
            ensure!(
                compat.thinking_format.as_deref().is_none_or(|v| [
                    "openai",
                    "deepseek",
                    "qwen",
                    "qwen-chat-template"
                ]
                .contains(&v)),
                "Invalid thinkingFormat"
            );
            for effort in model.thinking_level_map.values() {
                ensure!(
                    ["off", "minimal", "low", "medium", "high", "xhigh", "max"]
                        .contains(&effort.as_str()),
                    "Invalid thinking mapping"
                );
            }
        }
    }
    // Resolve references consistently at startup and reload, without rewriting
    // files. Otherwise a successful reload could leave the next resume unusable.
    // Malformed documents, syntax and limits still fail rather than falling back.
    let default = models.fallback_selection(&config, None)?;
    config.default_provider = default.provider;
    config.default_model = default.model.id;
    if let Some((provider, model, requested)) = auxiliary_reference(&config)? {
        config.auxiliary_model = if let Some(model) = models.find(provider, model) {
            let thinking =
                if requested == "off" || model.levels().iter().any(|level| level == requested) {
                    requested
                } else {
                    "off"
                };
            Some(format!("{provider}/{}/{thinking}", model.id))
        } else {
            // Do not silently bill an unrelated model for an optional task.
            None
        };
    }
    Ok((config, models))
}
async fn document<T: serde::de::DeserializeOwned + Serialize>(
    path: &Path,
    default: &T,
    create_template: bool,
) -> Result<T> {
    let bytes = match tokio::fs::read(path).await {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !create_template => {
            return Ok(serde_json::from_value(serde_json::to_value(default)?)?);
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // Publish complete templates atomically: concurrent initialization must never
            // see the empty file between create_new and an asynchronous write.
            let mut file = tempfile::NamedTempFile::new_in(
                path.parent().context("Missing configuration directory")?,
            )?;
            serde_json::to_writer_pretty(&mut file, default)?;
            file.as_file().sync_all()?;
            match file.persist_noclobber(path) {
                Ok(_) => {}
                Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.error.into()),
            }
            tokio::fs::read(path).await?
        }
        Err(e) => return Err(e.into()),
    };
    let value: Value = serde_json::from_slice(&bytes)
        .with_context(|| format!("Invalid JSON in {}", path.display()))?;
    ensure!(
        value.is_object(),
        "Configuration must be a JSON object in {}",
        path.display()
    );
    // Do not echo configuration values (they may contain credentials).
    serde_json::from_value(value)
        .map_err(|_| anyhow::anyhow!("Invalid configuration fields in {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn creates_templates_and_validates_selection() {
        let home = tempfile::tempdir().unwrap();
        let (config, models) = load(home.path()).await.unwrap();
        assert_eq!(models.default_selection(&config).unwrap().thinking, "off");
        assert_eq!(config.permission_timeout_ms, 180_000);
        assert_eq!(config.agent.request_timeout_ms, 120_000);
        assert_eq!(config.agent.stream_idle_timeout_ms, 300_000);
        assert_eq!(config.auxiliary_model, None);
        assert!(config.images.auto_resize);
        assert!(config.tool_grammars.is_empty());
        assert!(serde_json::to_value(&config).unwrap()["auxiliaryModel"].is_null());
        assert_eq!(
            serde_json::to_value(&config).unwrap()["permissionTimeoutMs"],
            180_000
        );
        for name in ["config.json", "models.json"] {
            let bytes = tokio::fs::read(home.path().join(".config/sparrow").join(name))
                .await
                .unwrap();
            let value: Value = serde_json::from_slice(&bytes).unwrap();
            assert!(value.get("version").is_none());
        }
        let file = home.path().join(".config/sparrow/config.json");
        tokio::fs::write(&file, br#"{"defaultModel":"missing"}"#)
            .await
            .unwrap();
        let (config, models) = load(home.path()).await.unwrap();
        assert_eq!(
            models.default_selection(&config).unwrap().model.id,
            "deepseek-flash"
        );
        assert_eq!(
            tokio::fs::read(&file).await.unwrap(),
            br#"{"defaultModel":"missing"}"#
        );
    }
    #[tokio::test]
    async fn gpt5_template_selects_and_encodes_only_supported_reasoning_efforts() {
        let home = tempfile::tempdir().unwrap();
        for (config, models) in [
            load(home.path()).await.unwrap(),
            reload(home.path()).await.unwrap(),
        ] {
            let provider = &models.providers["openai-responses"];
            let model = &provider.models[0];
            assert_eq!(model.id, "gpt-5");
            assert_eq!(model.levels(), ["high", "low", "medium", "minimal"]);
            for requested in [
                None,
                Some("off"),
                Some("xhigh"),
                Some("max"),
                Some("unknown"),
            ] {
                let selection = models
                    .select(&config, "openai-responses", "gpt-5", requested)
                    .unwrap();
                assert_eq!(selection.thinking, "minimal");
            }
            for effort in model.levels() {
                let selection = models
                    .select(&config, "openai-responses", "gpt-5", Some(&effort))
                    .unwrap();
                let session =
                    super::super::session::Session::new(home.path(), &selection, String::new());
                let request = super::super::model::request(&session, &selection, provider);
                let body = super::super::model::protocol::prepare(provider, &request)
                    .unwrap()
                    .request
                    .body;
                assert_eq!(body["reasoning"]["effort"], effort);
            }
        }
    }
    #[tokio::test]
    async fn reads_configuration_directly_without_rewriting_existing_files() {
        let home = tempfile::tempdir().unwrap();
        load(home.path()).await.unwrap();
        let path = home.path().join(".config/sparrow/config.json");
        let bytes = br#"{ "agent": {"requestTimeoutMs": 1000}, "permissionTimeoutMs": 75, "unused": "preserve me" }"#;
        tokio::fs::write(&path, bytes).await.unwrap();
        let (config, _) = load(home.path()).await.unwrap();
        assert_eq!(config.agent.request_timeout_ms, 1000);
        assert_eq!(config.permission_timeout_ms, 75);
        assert_eq!(tokio::fs::read(&path).await.unwrap(), bytes);
        for invalid in [
            "null",
            "[]",
            "{",
            r#"{"agent":{"requestTimeoutMs":0}}"#,
            r#"{"agent":{"streamIdleTimeoutMs":3600001}}"#,
            r#"{"permissionTimeoutMs":0}"#,
            r#"{"permissionTimeoutMs":-1}"#,
            r#"{"permissionTimeoutMs":1.5}"#,
            r#"{"permissionTimeoutMs":null}"#,
            r#"{"permissionTimeoutMs":"180000"}"#,
        ] {
            tokio::fs::write(&path, invalid).await.unwrap();
            assert!(load(home.path()).await.is_err());
            assert_eq!(tokio::fs::read_to_string(&path).await.unwrap(), invalid);
        }
    }
    #[tokio::test]
    async fn auxiliary_selection_is_optional_strict_and_independent_of_main_thinking() {
        let home = tempfile::tempdir().unwrap();
        let (mut config, mut models) = load(home.path()).await.unwrap();
        config.default_thinking_level = "high".into();
        config
            .model_thinking_levels
            .insert("deepseek/deepseek-flash".into(), "max".into());
        for reference in [None, Some(""), Some("  ")] {
            config.auxiliary_model = reference.map(String::from);
            assert!(models.auxiliary_selection(&config).unwrap().is_none());
        }
        config.auxiliary_model = Some("deepseek/deepseek-flash".into());
        let selected = models.auxiliary_selection(&config).unwrap().unwrap();
        assert_eq!(selected.provider, "deepseek");
        assert_eq!(selected.model.id, "deepseek-flash");
        assert_eq!(selected.thinking, "off");
        config.auxiliary_model = Some("deepseek/deepseek-flash/medium".into());
        assert_eq!(
            models
                .auxiliary_selection(&config)
                .unwrap()
                .unwrap()
                .thinking,
            "medium"
        );
        for reference in [
            "deepseek",
            "/deepseek-flash",
            "deepseek/",
            "deepseek/deepseek-flash/",
            "deepseek/deepseek-flash/medium/extra",
            "missing/deepseek-flash",
            "deepseek/missing",
            "deepseek/deepseek-flash/unknown",
            "deepseek /deepseek-flash",
        ] {
            config.auxiliary_model = Some(reference.into());
            assert!(
                models.auxiliary_selection(&config).is_err(),
                "accepted {reference}"
            );
        }
        models.providers.get_mut("deepseek").unwrap().models[0].reasoning = false;
        config.auxiliary_model = Some("deepseek/deepseek-flash/medium".into());
        assert!(models.auxiliary_selection(&config).is_err());
        config.auxiliary_model = Some("deepseek/deepseek-flash".into());
        assert_eq!(
            models
                .auxiliary_selection(&config)
                .unwrap()
                .unwrap()
                .thinking,
            "off"
        );
        let path = home.path().join(".config/sparrow/config.json");
        for invalid in [
            json!({"auxiliaryModel":42}),
            json!({"auxiliaryModel":true}),
            json!({"auxiliaryModel":[]}),
            json!({"auxiliaryModel":"deepseek/"}),
        ] {
            let bytes = serde_json::to_vec(&invalid).unwrap();
            tokio::fs::write(&path, &bytes).await.unwrap();
            assert!(load(home.path()).await.is_err());
            assert_eq!(tokio::fs::read(&path).await.unwrap(), bytes);
        }
    }

    #[tokio::test]
    async fn stale_auxiliary_references_are_disabled_or_fall_back_off_without_rewriting() {
        let home = tempfile::tempdir().unwrap();
        load(home.path()).await.unwrap();
        let path = home.path().join(".config/sparrow/config.json");
        for (reference, expected) in [
            ("missing/model", None),
            ("deepseek/deepseek-flash/unknown", Some("off")),
        ] {
            let bytes = serde_json::to_vec(&json!({"auxiliaryModel":reference})).unwrap();
            tokio::fs::write(&path, &bytes).await.unwrap();
            let (config, models) = load(home.path()).await.unwrap();
            assert_eq!(
                models
                    .auxiliary_selection(&config)
                    .unwrap()
                    .as_ref()
                    .map(|v| v.thinking.as_str()),
                expected
            );
            assert_eq!(tokio::fs::read(&path).await.unwrap(), bytes);
        }
    }

    #[tokio::test]
    async fn removed_and_unknown_provider_apis_fail_load_and_reload() {
        let home = tempfile::tempdir().unwrap();
        let (_, models) = load(home.path()).await.unwrap();
        let path = home.path().join(".config/sparrow/models.json");
        for api in ["openai-codex-responses", "unknown"] {
            let mut document = serde_json::to_value(&models).unwrap();
            document["providers"]["openai-responses"]["api"] = json!(api);
            tokio::fs::write(&path, serde_json::to_vec(&document).unwrap())
                .await
                .unwrap();
            assert!(
                load(home.path())
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("Unsupported provider API")
            );
            assert!(
                reload(home.path())
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("Unsupported provider API")
            );
        }
    }
    #[tokio::test]
    async fn responses_configuration_merges_capabilities_and_validates_image_limits() {
        let home = tempfile::tempdir().unwrap();
        let (_, models) = load(home.path()).await.unwrap();
        let provider = &models.providers["openai-responses"];
        assert_eq!(provider.api, "openai-responses");
        let model = &provider.models[0];
        let resize = model
            .input_limits
            .as_ref()
            .unwrap()
            .images
            .as_ref()
            .unwrap()
            .resize
            .as_ref()
            .unwrap();
        assert_eq!(resize.max_bytes, 4_718_592);
        let inherited: Compat = serde_json::from_value(json!({
            "supportsOpenAIGrammarTools":true,"supportsAdditionalTools":true,
            "supportsToolSearch":true,"supportsMidConvoSystemMessages":true}))
        .unwrap();
        let overrides: Compat = serde_json::from_value(json!({
            "supportsOpenAIGrammarTools":false,"supportsAdditionalTools":false}))
        .unwrap();
        let merged = inherited.merged(&overrides);
        assert_eq!(merged.supports_open_ai_grammar_tools, Some(false));
        assert_eq!(merged.supports_additional_tools, Some(false));
        assert_eq!(merged.supports_tool_search, Some(true));
        assert_eq!(merged.supports_mid_convo_system_messages, Some(true));
        assert_eq!(
            serde_json::to_value(&merged).unwrap()["supportsOpenAIGrammarTools"],
            false
        );
        let path = home.path().join(".config/sparrow/models.json");
        for invalid in [
            json!({"maxWidth":0}),
            json!({"maxHeight":0}),
            json!({"maxBytes":0}),
            json!({"jpegQuality":0}),
            json!({"jpegQuality":101}),
            json!({"maxWidth":-1}),
            json!({"maxBytes":1.5}),
            json!({"jpegQuality":"80"}),
            json!({"unknown":1}),
        ] {
            let mut document = serde_json::to_value(&models).unwrap();
            document["providers"]["openai-responses"]["models"][0]["inputLimits"]["images"]["resize"] =
                invalid;
            tokio::fs::write(&path, serde_json::to_vec(&document).unwrap())
                .await
                .unwrap();
            assert!(load(home.path()).await.is_err());
            assert!(reload(home.path()).await.is_err());
        }
        let mut document = serde_json::to_value(&models).unwrap();
        document["providers"]["openai-responses"]["models"][0]["inputLimits"]["images"]["resize"] =
            json!({"maxWidth":1000});
        tokio::fs::write(&path, serde_json::to_vec(&document).unwrap())
            .await
            .unwrap();
        let (_, loaded) = reload(home.path()).await.unwrap();
        let resize = loaded.providers["openai-responses"].models[0]
            .input_limits
            .as_ref()
            .unwrap()
            .images
            .as_ref()
            .unwrap()
            .resize
            .as_ref()
            .unwrap();
        assert_eq!(resize.max_width, 1000);
        assert_eq!(resize.max_height, 2000);
        assert_eq!(resize.jpeg_quality, 80);
    }

    #[tokio::test]
    async fn image_switch_and_grammar_definitions_are_validated_at_load_and_reload() {
        let home = tempfile::tempdir().unwrap();
        load(home.path()).await.unwrap();
        let path = home.path().join(".config/sparrow/config.json");
        let valid = json!({"images":{"autoResize":false},"toolGrammars":{
            "read":{"syntax":"regex","definition":"[\\s\\S]+","inputProperty":"path"}
        }});
        tokio::fs::write(&path, serde_json::to_vec(&valid).unwrap())
            .await
            .unwrap();
        let (config, _) = reload(home.path()).await.unwrap();
        assert!(!config.images.auto_resize);
        assert_eq!(config.tool_grammars["read"].input_property, "path");
        for invalid in [
            json!({"images":{"autoResize":1}}),
            json!({"toolGrammars":{"read":{"syntax":"unknown","definition":"rule","inputProperty":"path"}}}),
            json!({"toolGrammars":{"read":{"syntax":"regex","definition":"","inputProperty":"path"}}}),
            json!({"toolGrammars":{"read":{"syntax":"regex","definition":"rule","inputProperty":"wrong"}}}),
            json!({"toolGrammars":{"write":{"syntax":"regex","definition":"rule","inputProperty":"content"}}}),
            json!({"toolGrammars":{"unknown":{"syntax":"regex","definition":"rule","inputProperty":"input"}}}),
        ] {
            tokio::fs::write(&path, serde_json::to_vec(&invalid).unwrap())
                .await
                .unwrap();
            assert!(load(home.path()).await.is_err());
            assert!(reload(home.path()).await.is_err());
        }
    }

    #[test]
    fn credentials_are_lazy_and_optional() {
        assert_eq!(credential(None).unwrap(), None);
        assert!(credential(Some("$SPARROW_DEFINITELY_MISSING_KEY_TEST")).is_err());
        assert!(credential(Some("$INVALID-NAME")).is_err());
        assert!(credential(Some("$1INVALID")).is_err());
        assert!(credential(Some("!echo secret")).is_err());
        assert!(
            credential(Some("${SPARROW_DEFINITELY_MISSING_KEY_TEST}"))
                .unwrap_err()
                .to_string()
                .contains("Missing API key")
        );
    }
}
