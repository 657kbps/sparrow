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
    /// Optional provider/model[/thinkingLevel] for default subagents; None inherits the session.
    pub subagent_model: Option<String>,
    pub model_thinking_levels: BTreeMap<String, String>,
    pub enabled_models: Vec<String>,
    pub agent: AgentConfig,
    pub images: ImagesConfig,
    pub search: Option<SearchConfig>,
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
            subagent_model: None,
            model_thinking_levels: BTreeMap::new(),
            enabled_models: Vec::new(),
            agent: AgentConfig::default(),
            images: ImagesConfig::default(),
            search: None,
            compaction: CompactionConfig::default(),
            permission: json!({"*":"ask"}),
            permission_timeout_ms: 180_000,
        }
    }
}
/// Configuring a SearXNG endpoint enables both native web tools.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchConfig {
    pub base_url: String,
    pub api_key: Option<String>,
}
impl SearchConfig {
    pub(crate) fn validate(&self) -> Result<()> {
        let url = reqwest::Url::parse(&self.base_url).context("Invalid search.baseUrl")?;
        ensure!(
            matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
                && self.base_url.len() <= 4096
                && url.as_str().len() <= 4096,
            "search.baseUrl must be an HTTP(S) URL without credentials or fragment"
        );
        // Credentials are resolved lazily, just like model-provider API keys.
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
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
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CompactionConfig {
    pub enabled: bool,
    /// Only an explicitly configured legacy value overrides the model policy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reserve_tokens: Option<u64>,
    /// Legacy all-role retention budget, accepted but not reused for user retention.
    pub keep_recent_tokens: u64,
    pub auto_compact_token_limit: Option<u64>,
    pub summary_max_tokens: u64,
    pub mode: CompactionMode,
}
impl Default for CompactionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            reserve_tokens: None,
            keep_recent_tokens: 20000,
            auto_compact_token_limit: None,
            summary_max_tokens: 8192,
            mode: CompactionMode::Auto,
        }
    }
}
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CompactionMode {
    #[default]
    Auto,
    Local,
    Remote,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InputLimits {
    pub images: Option<ImageLimits>,
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageLimits {
    pub resize: Option<ImageResize>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact_token_limit: Option<u64>,
    #[serde(default = "effective_context_percent")]
    pub effective_context_window_percent: u64,
    /// Explicit opt-in to the adapter's Codex V2 opaque-item extension.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_compaction: Option<String>,
    pub max_tokens: u64,
    #[serde(default = "text_input")]
    pub input: Vec<String>,
    #[serde(default)]
    pub thinking_level_map: BTreeMap<String, Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_limits: Option<InputLimits>,
}
fn effective_context_percent() -> u64 {
    95
}
fn text_input() -> Vec<String> {
    vec!["text".into()]
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Provider {
    /// Rig dialect, independent of this provider's user-visible catalog name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rig_provider: Option<String>,
    pub api: String,
    pub base_url: String,
    pub api_key: Option<String>,
    /// Explicit Rig OAuth cache path; token authentication uses apiKey instead.
    #[serde(
        default,
        rename = "oauthCachePath",
        skip_serializing_if = "Option::is_none"
    )]
    pub auth_path: Option<PathBuf>,
    pub models: Vec<Model>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Models {
    pub providers: BTreeMap<String, Provider>,
    /// The original user document, never the composed catalog.
    #[serde(skip)]
    pub overrides: Value,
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
    pub fn scoped_selections(&self, config: &Config) -> Result<Vec<Selection>> {
        super::model_scope::resolve(self, config)
    }
    pub fn auxiliary_selection(&self, config: &Config) -> Result<Option<Selection>> {
        self.optional_selection(config.auxiliary_model.as_deref(), "auxiliaryModel")
    }
    pub fn subagent_selection(&self, config: &Config) -> Result<Option<Selection>> {
        self.optional_selection(config.subagent_model.as_deref(), "subagentModel")
    }
    fn optional_selection(
        &self,
        reference: Option<&str>,
        field: &str,
    ) -> Result<Option<Selection>> {
        let Some((provider, model, thinking)) = model_reference(reference, field)? else {
            return Ok(None);
        };
        let model = self
            .find(provider, model)
            .with_context(|| format!("{field} model does not exist"))?
            .clone();
        // References use provider effort values, not user-visible thinking labels.
        // Never inherit conversational defaults or per-model thinking overrides.
        let thinking = optional_thinking_level(&model, thinking)
            .with_context(|| format!("Invalid {field} thinking effort"))?;
        Ok(Some(Selection {
            provider: provider.into(),
            model,
            thinking,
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
        let scoped = self.scoped_selections(config)?;
        if !scoped.is_empty() {
            return Ok(scoped
                .iter()
                .find(|selection| {
                    selection.provider == config.default_provider
                        && selection.model.id == config.default_model
                })
                .unwrap_or(&scoped[0])
                .clone());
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
                // An automatic provider must not steal the fallback from an
                // explicitly configured provider (even an intentionally keyless one).
                self.providers
                    .iter()
                    .filter(|(name, _)| self.overrides["providers"].get(*name).is_some())
                    .find_map(|(name, p)| p.models.first().map(|m| (name.as_str(), m)))
                    .or_else(|| {
                        self.providers
                            .iter()
                            .filter(|(_, p)| super::auth::available(p))
                            .find_map(|(name, p)| p.models.first().map(|m| (name.as_str(), m)))
                    })
                    .or_else(|| {
                        self.providers
                            .iter()
                            .find_map(|(name, p)| p.models.first().map(|m| (name.as_str(), m)))
                    })
            })
            .context("No available models")?;
        self.select(config, provider, &model.id, None)
    }
    pub fn default_selection(&self, config: &Config) -> Result<Selection> {
        let scoped = self.scoped_selections(config)?;
        if !scoped.is_empty() {
            return Ok(scoped
                .iter()
                .find(|selection| {
                    selection.provider == config.default_provider
                        && selection.model.id == config.default_model
                })
                .unwrap_or(&scoped[0])
                .clone());
        }
        self.select(
            config,
            &config.default_provider,
            &config.default_model,
            None,
        )
    }
}
impl Model {
    pub fn effective_context_window(&self) -> u64 {
        ((u128::from(self.context_window) * u128::from(self.effective_context_window_percent))
            / 100)
            .min(u128::from(u64::MAX)) as u64
    }
    pub fn auto_compact_limit(&self) -> Option<u64> {
        let default = ((u128::from(self.context_window) * 9) / 10) as u64;
        if self.context_window == 0 {
            self.auto_compact_token_limit
        } else {
            Some(
                self.auto_compact_token_limit
                    .map_or(default, |limit| limit.min(default)),
            )
        }
    }
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            !self.id.is_empty()
                && !self.name.is_empty()
                && !self.id.chars().any(char::is_control)
                && !self.name.chars().any(char::is_control),
            "Invalid model ID/name"
        );
        ensure!(
            self.max_tokens > 0 && self.max_tokens <= self.context_window,
            "Invalid model token limits"
        );
        ensure!(
            (1..=100).contains(&self.effective_context_window_percent)
                && self.auto_compact_token_limit != Some(0)
                && self
                    .remote_compaction
                    .as_deref()
                    .is_none_or(|value| value == "codex-v2"),
            "Invalid model compaction policy"
        );
        ensure!(
            self.input.iter().any(|input| input == "text"),
            "Model must accept text"
        );
        if let Some(resize) = self
            .input_limits
            .as_ref()
            .and_then(|limits| limits.images.as_ref())
            .and_then(|images| images.resize.as_ref())
        {
            resize.validate()?;
        }
        for effort in self.thinking_level_map.values().flatten() {
            ensure!(
                ["off", "minimal", "low", "medium", "high", "xhigh", "max"]
                    .contains(&effort.as_str()),
                "Invalid thinking mapping"
            );
        }
        ensure!(
            !self.levels().is_empty(),
            "Model has no supported thinking levels"
        );
        Ok(())
    }
    pub fn levels(&self) -> Vec<String> {
        if !self.thinking_level_map.is_empty() {
            let mut levels: Vec<_> = self
                .thinking_level_map
                .iter()
                .filter(|(_, v)| v.is_some() && (self.reasoning || v.as_deref() == Some("off")))
                .map(|(k, _)| k.clone())
                .collect();
            let standard = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];
            if levels
                .iter()
                .all(|level| standard.contains(&level.as_str()))
            {
                levels.sort_by_key(|level| {
                    standard
                        .iter()
                        .position(|candidate| candidate == level)
                        .unwrap()
                });
            }
            return levels;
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
            .and_then(|effort| effort.as_deref())
            .unwrap_or(thinking)
    }
    pub fn reasoning_effort<'a>(&'a self, thinking: &'a str) -> Option<&'a str> {
        if !self.reasoning
            || self
                .thinking_level_map
                .get(thinking)
                .is_some_and(Option::is_none)
        {
            None
        } else {
            Some(if thinking == "off" {
                "off"
            } else {
                self.effort(thinking)
            })
        }
    }
}
/// Resolve optional-task effort values to the labels used by Selection and the
/// request adapters. `off` remains valid even if a model does not expose that label.
fn optional_thinking_level(model: &Model, effort: &str) -> Option<String> {
    if effort == "off" {
        return Some("off".into());
    }
    model
        .levels()
        .into_iter()
        .find(|level| model.effort(level) == effort)
}

fn model_reference<'a>(
    reference: Option<&'a str>,
    field: &str,
) -> Result<Option<(&'a str, &'a str, &'a str)>> {
    let Some(reference) = reference.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let parts: Vec<_> = reference.split('/').collect();
    ensure!(
        (2..=3).contains(&parts.len()) && parts.iter().all(|v| !v.is_empty() && *v == v.trim()),
        "{field} must be provider/model or provider/model/thinkingLevel"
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
    let defaults: Value = serde_json::from_str(include_str!("../../assets/models.example.json"))?;
    let overrides: Value = document(&directory.join("models.json"), &defaults, !reload).await?;
    let models = catalog_models(home, &overrides)?;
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
    ensure!(
        config.compaction.auto_compact_token_limit != Some(0)
            && config.compaction.summary_max_tokens > 0,
        "Invalid compaction token limits"
    );
    crate::core::permissions::validate(&config.permission)?;
    if let Some(search) = &config.search {
        search.validate()?;
    }
    // Resolve references consistently at startup and reload, without rewriting
    // files. Otherwise a successful reload could leave the next resume unusable.
    // Malformed documents, syntax and limits still fail rather than falling back.
    let default = models.fallback_selection(&config, None)?;
    config.default_provider = default.provider;
    config.default_model = default.model.id;
    for (field, reference) in [
        ("auxiliaryModel", &mut config.auxiliary_model),
        ("subagentModel", &mut config.subagent_model),
    ] {
        if let Some((provider, model, requested)) = model_reference(reference.as_deref(), field)? {
            *reference = if let Some(model) = models.find(provider, model) {
                let thinking = if optional_thinking_level(model, requested).is_some() {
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
    }
    Ok((config, models))
}
pub(crate) fn catalog_models(home: &Path, overrides: &Value) -> Result<Models> {
    let mut models = super::model_catalog::compose(overrides)?;
    for provider in models.providers.values_mut() {
        if provider.api == "openai-codex-responses" && provider.auth_path.is_none() {
            provider.auth_path = Some(super::auth::path(home));
        }
        ensure!(
            provider.rig_provider.as_deref().is_none_or(|kind| [
                "openai",
                "deepseek",
                "xiaomimimo",
                "chatgpt"
            ]
            .contains(&kind)),
            "Unsupported Rig provider"
        );
        ensure!(
            provider.rig_provider.as_deref() != Some("chatgpt")
                || provider.api == "openai-codex-responses",
            "ChatGPT requires openai-codex-responses"
        );
        ensure!(
            provider.api != "openai-codex-responses"
                || provider
                    .rig_provider
                    .as_deref()
                    .is_none_or(|kind| kind == "chatgpt"),
            "Subscription API requires Rig ChatGPT"
        );
        ensure!(
            !matches!(
                provider.rig_provider.as_deref(),
                Some("deepseek" | "xiaomimimo")
            ) || provider.api == "openai-completions",
            "Selected Rig provider requires openai-completions"
        );
        ensure!(
            provider
                .auth_path
                .as_ref()
                .is_none_or(|path| path.is_absolute()),
            "oauthCachePath must be absolute"
        );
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
            ensure!(ids.insert(&model.id), "Invalid or duplicate model ID");
            model.validate()?;
        }
    }
    Ok(models)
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

    fn responses_models() -> Value {
        json!({
            "providers": {
                "openai-responses": {
                    "rigProvider": "openai",
                    "api": "openai-responses",
                    "baseUrl": "https://api.openai.com/v1",
                    "apiKey": "$OPENAI_API_KEY",
                    "models": [{
                        "id": "gpt-5",
                        "name": "GPT-5",
                        "reasoning": true,
                        "thinkingLevelMap": {
                            "minimal": "minimal",
                            "low": "low",
                            "medium": "medium",
                            "high": "high"
                        },
                        "input": ["text", "image"],
                        "contextWindow": 400000,
                        "maxTokens": 128000,
                        "inputLimits": {
                            "images": {
                                "resize": {
                                    "maxWidth": 2000,
                                    "maxHeight": 2000,
                                    "maxBytes": 4718592,
                                    "jpegQuality": 80
                                }
                            }
                        }
                    }]
                }
            }
        })
    }

    #[tokio::test]
    async fn rejects_unsupported_or_conflicting_rig_dialects_without_rewriting() {
        let home = tempfile::tempdir().unwrap();
        load(home.path()).await.unwrap();
        let file = home.path().join(".config/sparrow/models.json");
        for (kind, api) in [
            ("unknown", "openai-completions"),
            ("chatgpt", "openai-completions"),
            ("deepseek", "openai-responses"),
            ("openai", "openai-codex-responses"),
        ] {
            let bytes = serde_json::to_vec(&serde_json::json!({"providers":{"example":{"rigProvider":kind,"api":api,"baseUrl":"http://localhost/v1","models":[]}}})).unwrap();
            tokio::fs::write(&file, &bytes).await.unwrap();
            assert!(load(home.path()).await.is_err());
            assert_eq!(tokio::fs::read(&file).await.unwrap(), bytes);
        }
    }

    #[tokio::test]
    async fn creates_templates_and_validates_selection() {
        let home = tempfile::tempdir().unwrap();
        let (config, models) = load(home.path()).await.unwrap();
        assert_eq!(
            models
                .providers
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["deepseek", "openai-codex"]
        );
        assert_eq!(
            models.providers["deepseek"].base_url,
            "https://api.deepseek.com"
        );
        assert_eq!(models.default_selection(&config).unwrap().thinking, "off");
        assert_eq!(config.permission_timeout_ms, 180_000);
        assert_eq!(config.agent.request_timeout_ms, 120_000);
        assert_eq!(config.agent.stream_idle_timeout_ms, 300_000);
        assert_eq!(config.auxiliary_model, None);
        assert_eq!(config.subagent_model, None);
        assert!(
            serde_json::to_value(&config)
                .unwrap()
                .get("subagentThinkingLevel")
                .is_none()
        );
        assert!(serde_json::to_value(&config).unwrap()["subagentModel"].is_null());
        assert!(config.images.auto_resize);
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
        load(home.path()).await.unwrap();
        tokio::fs::write(
            home.path().join(".config/sparrow/models.json"),
            serde_json::to_vec(&responses_models()).unwrap(),
        )
        .await
        .unwrap();
        for (config, models) in [
            load(home.path()).await.unwrap(),
            reload(home.path()).await.unwrap(),
        ] {
            let provider = &models.providers["openai-responses"];
            let model = &provider.models[0];
            assert_eq!(model.id, "gpt-5");
            assert_eq!(model.levels(), ["minimal", "low", "medium", "high"]);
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
                let body = super::super::model::rig_request(&request, provider).unwrap();
                assert!(body.options.reasoning.is_some());
            }
        }
    }
    #[tokio::test]
    async fn reads_configuration_directly_without_rewriting_existing_files() {
        let home = tempfile::tempdir().unwrap();
        load(home.path()).await.unwrap();
        let path = home.path().join(".config/sparrow/config.json");
        let bytes = br#"{ "agent": {"requestTimeoutMs": 1000}, "permissionTimeoutMs": 75 }"#;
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
    async fn unknown_configuration_fields_are_ignored_without_rewriting() {
        let home = tempfile::tempdir().unwrap();
        load(home.path()).await.unwrap();
        let path = home.path().join(".config/sparrow/config.json");
        let bytes = serde_json::to_vec(&json!({
            "unknown": {"nested": [null, true, 42]},
            "toolGrammars": {"read": {"syntax": "unknown"}},
            "modelCatalog": {"enabled": false},
            "permissionTimeoutMs": 75,
            "agent": {"requestTimeoutMs": 1000, "unknown": []},
            "images": {"autoResize": false, "unknown": true},
            "compaction": {"summaryMaxTokens": 1024, "unknown": null},
            "search": {"baseUrl": "https://example.com", "unknown": {}}
        }))
        .unwrap();
        tokio::fs::write(&path, &bytes).await.unwrap();
        for (config, _) in [
            load(home.path()).await.unwrap(),
            reload(home.path()).await.unwrap(),
        ] {
            assert_eq!(config.permission_timeout_ms, 75);
            assert_eq!(config.agent.request_timeout_ms, 1000);
            assert_eq!(config.agent.stream_idle_timeout_ms, 300_000);
            assert!(!config.images.auto_resize);
            assert_eq!(config.compaction.summary_max_tokens, 1024);
            assert!(config.compaction.enabled);
            assert_eq!(config.search.unwrap().base_url, "https://example.com");
        }
        assert_eq!(tokio::fs::read(&path).await.unwrap(), bytes);
    }

    #[tokio::test]
    async fn unknown_model_fields_are_ignored_without_rewriting() {
        let home = tempfile::tempdir().unwrap();
        load(home.path()).await.unwrap();
        let path = home.path().join(".config/sparrow/models.json");
        let mut document = responses_models();
        document["unknown"] = json!([null, {"anything": true}]);
        let provider = &mut document["providers"]["openai-responses"];
        provider["unknown"] = json!(42);
        let model = &mut provider["models"][0];
        model["unknown"] = json!(false);
        model["inputLimits"]["unknown"] = json!({});
        model["inputLimits"]["images"]["unknown"] = json!([]);
        model["inputLimits"]["images"]["resize"] = json!({"maxWidth": 1000, "unknown": "ignored"});
        let bytes = serde_json::to_vec(&document).unwrap();
        tokio::fs::write(&path, &bytes).await.unwrap();
        for (_, models) in [
            load(home.path()).await.unwrap(),
            reload(home.path()).await.unwrap(),
        ] {
            let provider = &models.providers["openai-responses"];
            assert_eq!(provider.api, "openai-responses");
            let model = &provider.models[0];
            assert_eq!(model.id, "gpt-5");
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
            assert_eq!(resize.max_width, 1000);
            assert_eq!(resize.max_height, 2000);
            assert_eq!(resize.jpeg_quality, 80);
        }
        assert_eq!(tokio::fs::read(&path).await.unwrap(), bytes);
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
    async fn subagent_selection_is_optional_strict_and_independent_of_main_thinking() {
        let home = tempfile::tempdir().unwrap();
        let (mut config, mut models) = load(home.path()).await.unwrap();
        config.default_thinking_level = "high".into();
        config
            .model_thinking_levels
            .insert("deepseek/deepseek-flash".into(), "max".into());
        for reference in [None, Some(""), Some("  ")] {
            config.subagent_model = reference.map(String::from);
            assert!(models.subagent_selection(&config).unwrap().is_none());
        }
        for (reference, thinking) in [
            ("deepseek/deepseek-flash", "off"),
            ("deepseek/deepseek-flash/off", "off"),
            ("deepseek/deepseek-flash/medium", "medium"),
        ] {
            config.subagent_model = Some(reference.into());
            let selected = models.subagent_selection(&config).unwrap().unwrap();
            assert_eq!(selected.provider, "deepseek");
            assert_eq!(selected.model.id, "deepseek-flash");
            assert_eq!(selected.thinking, thinking);
        }
        for reference in [
            "deepseek-flash",
            "/deepseek-flash",
            "deepseek/",
            "deepseek/deepseek-flash/",
            "deepseek/deepseek-flash/medium/extra",
            "missing/deepseek-flash",
            "deepseek/missing",
            "deepseek/deepseek-flash/unknown",
            "deepseek /deepseek-flash",
        ] {
            config.subagent_model = Some(reference.into());
            assert!(
                models.subagent_selection(&config).is_err(),
                "accepted {reference}"
            );
        }
        models.providers.get_mut("deepseek").unwrap().models[0].reasoning = false;
        config.subagent_model = Some("deepseek/deepseek-flash/medium".into());
        assert!(models.subagent_selection(&config).is_err());
        for reference in ["deepseek/deepseek-flash", "deepseek/deepseek-flash/off"] {
            config.subagent_model = Some(reference.into());
            assert_eq!(
                models
                    .subagent_selection(&config)
                    .unwrap()
                    .unwrap()
                    .thinking,
                "off"
            );
        }
    }

    #[tokio::test]
    async fn subagent_model_is_optional_and_validated_on_load_and_reload() {
        let home = tempfile::tempdir().unwrap();
        load(home.path()).await.unwrap();
        let path = home.path().join(".config/sparrow/config.json");
        for (value, expected) in [
            (json!(null), None),
            (json!(""), None),
            (json!("  "), None),
            (json!("deepseek/deepseek-flash"), Some("off")),
            (json!("deepseek/deepseek-flash/off"), Some("off")),
            (json!("deepseek/deepseek-flash/high"), Some("high")),
        ] {
            let bytes = serde_json::to_vec(&json!({"subagentModel": value})).unwrap();
            tokio::fs::write(&path, &bytes).await.unwrap();
            for (config, models) in [
                load(home.path()).await.unwrap(),
                reload(home.path()).await.unwrap(),
            ] {
                let selected = models.subagent_selection(&config).unwrap();
                assert_eq!(selected.as_ref().map(|v| v.thinking.as_str()), expected);
                if let Some(selected) = selected {
                    assert_eq!(selected.provider, "deepseek");
                    assert_eq!(selected.model.id, "deepseek-flash");
                }
            }
            assert_eq!(tokio::fs::read(&path).await.unwrap(), bytes);
        }
        for value in [
            json!(42),
            json!(true),
            json!([]),
            json!({}),
            json!("deepseek-flash"),
            json!("/deepseek-flash"),
            json!("deepseek/"),
            json!("deepseek/deepseek-flash/"),
            json!("deepseek/deepseek-flash/high/extra"),
            json!("deepseek /deepseek-flash"),
        ] {
            let bytes = serde_json::to_vec(&json!({"subagentModel": value})).unwrap();
            tokio::fs::write(&path, &bytes).await.unwrap();
            assert!(load(home.path()).await.is_err(), "accepted {value}");
            assert!(reload(home.path()).await.is_err(), "accepted {value}");
            assert_eq!(tokio::fs::read(&path).await.unwrap(), bytes);
        }
    }

    #[test]
    fn optional_effort_suffix_resolves_values_not_labels_for_both_fields() {
        let home = tempfile::tempdir().unwrap();
        for (reasoning, mapping, cases) in [
            (
                true,
                json!({"Thinking off":"off", "Thinking on":"high"}),
                vec![
                    ("high", Some("Thinking on")),
                    ("off", Some("off")),
                    ("Thinking on", None),
                    ("Thinking off", None),
                    ("low", None),
                ],
            ),
            (
                true,
                json!({"Thinking off":"off", "Thinking on":"high", "low":null}),
                vec![("high", Some("Thinking on")), ("low", None)],
            ),
            (
                true,
                json!({"Thinking off":"off", "high":null}),
                vec![("high", None), ("off", Some("off"))],
            ),
            (
                false,
                json!({"Thinking off":"off", "Thinking on":"high"}),
                vec![("high", None), ("Thinking on", None), ("off", Some("off"))],
            ),
            (
                true,
                json!({"Thinking on":"high"}),
                vec![("high", Some("Thinking on")), ("off", Some("off"))],
            ),
            (
                true,
                json!({}),
                vec![
                    ("off", Some("off")),
                    ("minimal", Some("minimal")),
                    ("low", Some("low")),
                    ("medium", Some("medium")),
                    ("high", Some("high")),
                    ("xhigh", Some("xhigh")),
                    ("max", Some("max")),
                    ("Thinking on", None),
                ],
            ),
            (false, json!({}), vec![("high", None), ("off", Some("off"))]),
        ] {
            let mut document = responses_models();
            let model = &mut document["providers"]["openai-responses"]["models"][0];
            model["reasoning"] = json!(reasoning);
            model["thinkingLevelMap"] = mapping.clone();
            let models = catalog_models(home.path(), &document).unwrap();
            for field in ["auxiliaryModel", "subagentModel"] {
                for (requested, expected) in &cases {
                    let reference = format!("openai-responses/gpt-5/{requested}");
                    let config: Config = serde_json::from_value(json!({
                        field: reference,
                        "defaultThinkingLevel":"max",
                        "modelThinkingLevels":{"openai-responses/gpt-5":"Thinking on"}
                    }))
                    .unwrap();
                    let selected = if field == "auxiliaryModel" {
                        models.auxiliary_selection(&config)
                    } else {
                        models.subagent_selection(&config)
                    };
                    let context =
                        format!("{field}: {requested}, reasoning={reasoning}, map={mapping}");
                    if let Some(expected) = expected {
                        let selected = selected.expect(&context).unwrap();
                        assert_eq!(selected.provider, "openai-responses", "{context}");
                        assert_eq!(selected.model.id, "gpt-5", "{context}");
                        assert_eq!(selected.thinking, *expected, "{context}");
                        assert_eq!(
                            selected.model.effort(&selected.thinking),
                            *requested,
                            "{context}"
                        );
                    } else {
                        let error = selected.expect_err(&context);
                        assert!(error.to_string().contains(field), "{context}: {error}");
                    }
                }
                let config: Config =
                    serde_json::from_value(json!({field:"openai-responses/gpt-5"})).unwrap();
                let selected = models
                    .optional_selection(
                        if field == "auxiliaryModel" {
                            config.auxiliary_model.as_deref()
                        } else {
                            config.subagent_model.as_deref()
                        },
                        field,
                    )
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    selected.thinking, "off",
                    "{field}: omitted suffix, map={mapping}"
                );
            }
        }
    }

    #[tokio::test]
    async fn optional_effort_suffix_load_and_reload_preserve_values_and_normalize_labels_off() {
        let home = tempfile::tempdir().unwrap();
        load(home.path()).await.unwrap();
        let directory = home.path().join(".config/sparrow");
        let path = directory.join("config.json");
        let models_path = directory.join("models.json");
        for reasoning in [true, false] {
            let mut document = responses_models();
            let model = &mut document["providers"]["openai-responses"]["models"][0];
            model["reasoning"] = json!(reasoning);
            model["thinkingLevelMap"] = json!({
                "Thinking off":"off", "Thinking on":"high", "low":null
            });
            let models_bytes = serde_json::to_vec(&document).unwrap();
            tokio::fs::write(&models_path, &models_bytes).await.unwrap();
            for field in ["auxiliaryModel", "subagentModel"] {
                for requested in [
                    "high",
                    "off",
                    "Thinking on",
                    "Thinking off",
                    "low",
                    "unknown",
                ] {
                    let expected_effort = if reasoning && requested == "high" {
                        "high"
                    } else {
                        "off"
                    };
                    let expected_label = if expected_effort == "high" {
                        "Thinking on"
                    } else {
                        "off"
                    };
                    let bytes = serde_json::to_vec(&json!({
                        field: format!("openai-responses/gpt-5/{requested}"),
                        "defaultThinkingLevel":"Thinking on",
                        "modelThinkingLevels":{"openai-responses/gpt-5":"Thinking on"}
                    }))
                    .unwrap();
                    tokio::fs::write(&path, &bytes).await.unwrap();
                    for (config, models) in [
                        load(home.path()).await.unwrap(),
                        reload(home.path()).await.unwrap(),
                    ] {
                        let context = format!("{field}: {requested}, reasoning={reasoning}");
                        assert_eq!(
                            serde_json::to_value(&config).unwrap()[field],
                            format!("openai-responses/gpt-5/{expected_effort}"),
                            "{context}"
                        );
                        let selected = if field == "auxiliaryModel" {
                            models.auxiliary_selection(&config)
                        } else {
                            models.subagent_selection(&config)
                        }
                        .unwrap()
                        .unwrap();
                        assert_eq!(selected.thinking, expected_label, "{context}");
                        assert_eq!(
                            selected.model.effort(&selected.thinking),
                            expected_effort,
                            "{context}"
                        );
                    }
                    assert_eq!(tokio::fs::read(&path).await.unwrap(), bytes);
                    assert_eq!(tokio::fs::read(&models_path).await.unwrap(), models_bytes);
                }
            }
        }
    }

    #[tokio::test]
    async fn stale_optional_references_are_disabled_or_fall_back_off_without_rewriting() {
        let home = tempfile::tempdir().unwrap();
        load(home.path()).await.unwrap();
        let path = home.path().join(".config/sparrow/config.json");
        for field in ["auxiliaryModel", "subagentModel"] {
            for (reference, expected) in [
                ("missing/model", None),
                ("deepseek/missing", None),
                ("deepseek/missing/high", None),
                ("deepseek/deepseek-flash/unknown", Some("off")),
            ] {
                let bytes = serde_json::to_vec(&json!({field: reference})).unwrap();
                tokio::fs::write(&path, &bytes).await.unwrap();
                for (config, models) in [
                    load(home.path()).await.unwrap(),
                    reload(home.path()).await.unwrap(),
                ] {
                    let selected = if field == "auxiliaryModel" {
                        models.auxiliary_selection(&config)
                    } else {
                        models.subagent_selection(&config)
                    }
                    .unwrap();
                    assert_eq!(
                        selected.as_ref().map(|v| v.thinking.as_str()),
                        expected,
                        "{field}: {reference}"
                    );
                    if expected.is_none() {
                        let normalized = if field == "auxiliaryModel" {
                            &config.auxiliary_model
                        } else {
                            &config.subagent_model
                        };
                        assert!(normalized.is_none());
                    }
                }
                assert_eq!(tokio::fs::read(&path).await.unwrap(), bytes);
            }
        }
    }

    #[tokio::test]
    async fn stale_optional_thinking_on_non_reasoning_models_falls_back_off_without_rewriting() {
        let home = tempfile::tempdir().unwrap();
        let (_, mut models) = load(home.path()).await.unwrap();
        models.providers.get_mut("deepseek").unwrap().models[0].reasoning = false;
        let models_path = home.path().join(".config/sparrow/models.json");
        let models_bytes = serde_json::to_vec(&models).unwrap();
        tokio::fs::write(&models_path, &models_bytes).await.unwrap();
        let path = home.path().join(".config/sparrow/config.json");
        for field in ["auxiliaryModel", "subagentModel"] {
            let bytes =
                serde_json::to_vec(&json!({field: "deepseek/deepseek-flash/high"})).unwrap();
            tokio::fs::write(&path, &bytes).await.unwrap();
            for (config, models) in [
                load(home.path()).await.unwrap(),
                reload(home.path()).await.unwrap(),
            ] {
                let selected = if field == "auxiliaryModel" {
                    models.auxiliary_selection(&config)
                } else {
                    models.subagent_selection(&config)
                }
                .unwrap()
                .unwrap();
                assert_eq!(selected.model.id, "deepseek-flash");
                assert!(!selected.model.reasoning);
                assert_eq!(selected.thinking, "off");
            }
            assert_eq!(tokio::fs::read(&path).await.unwrap(), bytes);
            assert_eq!(tokio::fs::read(&models_path).await.unwrap(), models_bytes);
        }
    }

    #[tokio::test]
    async fn unknown_provider_apis_fail_load_and_reload() {
        let home = tempfile::tempdir().unwrap();
        load(home.path()).await.unwrap();
        let path = home.path().join(".config/sparrow/models.json");
        for api in ["unknown", "unsupported"] {
            let mut document = responses_models();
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
        load(home.path()).await.unwrap();
        let path = home.path().join(".config/sparrow/models.json");
        tokio::fs::write(&path, serde_json::to_vec(&responses_models()).unwrap())
            .await
            .unwrap();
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
        let mut legacy = serde_json::to_value(provider).unwrap();
        legacy["compat"] = json!({"supportsFinishReason":false});
        let legacy: Provider = serde_json::from_value(legacy).unwrap();
        assert_eq!(legacy.api, provider.api);
        for invalid in [
            json!({"maxWidth":0}),
            json!({"maxHeight":0}),
            json!({"maxBytes":0}),
            json!({"jpegQuality":0}),
            json!({"jpegQuality":101}),
            json!({"maxWidth":-1}),
            json!({"maxBytes":1.5}),
            json!({"jpegQuality":"80"}),
        ] {
            let mut document = responses_models();
            document["providers"]["openai-responses"]["models"][0]["inputLimits"]["images"]["resize"] =
                invalid;
            tokio::fs::write(&path, serde_json::to_vec(&document).unwrap())
                .await
                .unwrap();
            assert!(load(home.path()).await.is_err());
            assert!(reload(home.path()).await.is_err());
        }
        let mut document = responses_models();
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
    async fn image_switch_is_validated_at_load_and_reload() {
        let home = tempfile::tempdir().unwrap();
        load(home.path()).await.unwrap();
        let path = home.path().join(".config/sparrow/config.json");
        let valid = json!({"images":{"autoResize":false}});
        tokio::fs::write(&path, serde_json::to_vec(&valid).unwrap())
            .await
            .unwrap();
        let (config, _) = reload(home.path()).await.unwrap();
        assert!(!config.images.auto_resize);
        for invalid in [
            json!({"images":{"autoResize":1}}),
            json!({"images":{"autoResize":null}}),
        ] {
            tokio::fs::write(&path, serde_json::to_vec(&invalid).unwrap())
                .await
                .unwrap();
            assert!(load(home.path()).await.is_err());
            assert!(reload(home.path()).await.is_err());
        }
    }

    #[tokio::test]
    async fn search_configuration_is_optional_validated_and_not_rewritten() {
        let home = tempfile::tempdir().unwrap();
        let (config, _) = load(home.path()).await.unwrap();
        assert!(config.search.is_none());
        let path = home.path().join(".config/sparrow/config.json");
        for search in [
            json!(null),
            json!({"baseUrl":"http://127.0.0.1:8080"}),
            json!({"baseUrl":"https://search.example.com/prefix/search", "apiKey":"$SPARROW_MISSING_SEARCH_TEST_KEY"}),
            json!({"baseUrl":"https://example.com", "unknown":true}),
        ] {
            let bytes = serde_json::to_vec(&json!({"search":search})).unwrap();
            tokio::fs::write(&path, &bytes).await.unwrap();
            for (config, _) in [
                load(home.path()).await.unwrap(),
                reload(home.path()).await.unwrap(),
            ] {
                assert_eq!(config.search.is_some(), !search.is_null());
            }
            assert_eq!(tokio::fs::read(&path).await.unwrap(), bytes);
        }
        for search in [
            json!({}),
            json!(true),
            json!({"baseUrl":42}),
            json!({"baseUrl":"file:///tmp/search"}),
            json!({"baseUrl":"https://user:secret@example.com"}),
            json!({"baseUrl":"https://example.com/#fragment"}),
            json!({"baseUrl":"https://example.com", "apiKey":42}),
        ] {
            let bytes = serde_json::to_vec(&json!({"search":search})).unwrap();
            tokio::fs::write(&path, &bytes).await.unwrap();
            assert!(load(home.path()).await.is_err(), "accepted {search}");
            assert!(reload(home.path()).await.is_err(), "accepted {search}");
            assert_eq!(tokio::fs::read(&path).await.unwrap(), bytes);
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
