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
    /// provider/model[/thinkingLevel]; wrap slash-containing providers or model IDs in < >.
    pub default_model: String,
    pub auxiliary_model: Option<String>,
    /// Optional provider/model[/thinkingLevel] for default subagents; None inherits the session.
    pub default_subagent_model: Option<String>,
    /// Per-model canonical effort values, keyed by provider/model (with < > escaping).
    pub default_thinking_levels: BTreeMap<String, String>,
    /// Model identity patterns only; thinking levels come from default_thinking_levels.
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
            default_model: "deepseek/deepseek-flash/off".into(),
            auxiliary_model: None,
            default_subagent_model: None,
            default_thinking_levels: BTreeMap::new(),
            enabled_models: Vec::new(),
            agent: AgentConfig::default(),
            images: ImagesConfig::default(),
            search: None,
            compaction: CompactionConfig::default(),
            permission: default_permission(),
            permission_timeout_ms: 180_000,
        }
    }
}
/// Defaults apply only when `permission` is omitted, never over an explicit
/// policy. Keep command names explicit: `Get-*` also includes content reads and
/// provider-specific operations that need a separate trust decision.
fn default_permission() -> Value {
    let mut pwsh = json!({"*": "ask"});
    for command in [
        "Get-Command",
        "Get-Location",
        "Get-ChildItem",
        "Get-Date",
        "Test-Path",
        "Split-Path",
        "Join-Path",
        "Select-Object",
        "Sort-Object",
        "Group-Object",
        "Measure-Object",
        "Compare-Object",
        "Get-Unique",
        "Get-Member",
    ] {
        pwsh[command] = json!("allow");
        pwsh[format!("{command} *")] = json!("allow");
    }
    json!({"*": "ask", "pwsh": pwsh})
}

impl Config {
    fn default_reference(&self) -> Result<(&str, &str, &str)> {
        model_reference(Some(&self.default_model), "defaultModel")?
            .context("defaultModel must not be empty")
    }

    fn model_thinking_level(&self, provider: &str, model: &str) -> Option<&str> {
        // Prefer unambiguous canonical keys, retaining legacy unbracketed keys.
        self.default_thinking_levels
            .get(&format_model_reference(provider, model, None))
            .or_else(|| {
                self.default_thinking_levels
                    .get(&format!("{provider}/{model}"))
            })
            .or_else(|| {
                self.default_thinking_levels
                    .iter()
                    .find_map(|(reference, level)| {
                        let (name, id) = model_identity(reference).ok()?;
                        (name == Some(provider) && id == model).then_some(level)
                    })
            })
            .map(String::as_str)
    }
}

pub(crate) const THINKING_LEVELS: [&str; 7] =
    ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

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
}
impl Default for CompactionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            reserve_tokens: None,
            keep_recent_tokens: 20000,
            auto_compact_token_limit: None,
            summary_max_tokens: 8192,
        }
    }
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
    pub max_tokens: u64,
    #[serde(default = "text_input")]
    pub input: Vec<String>,
    /// Canonical effort -> display label; null disables a level. An empty map
    /// uses standard levels, while a nonempty map lists the supported levels.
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
        let default_thinking = config.default_reference()?.2;
        let configured = config.model_thinking_level(provider, &model.id);
        let requested = thinking.or(configured).unwrap_or(default_thinking);
        let thinking = levels
            .iter()
            .find(|v| v.as_str() == requested)
            .or_else(|| configured.and_then(|default| levels.iter().find(|v| *v == default)))
            .or_else(|| levels.iter().find(|v| v.as_str() == default_thinking))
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
        self.optional_selection(
            config.default_subagent_model.as_deref(),
            "defaultSubagentModel",
        )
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
        // References use built-in effort values, never user-visible labels.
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
        let (default_provider, default_model, _) = config.default_reference()?;
        let scoped = self.scoped_selections(config)?;
        if !scoped.is_empty() {
            return Ok(scoped
                .iter()
                .find(|selection| {
                    selection.provider == default_provider && selection.model.id == default_model
                })
                .unwrap_or(&scoped[0])
                .clone());
        }
        if self.find(default_provider, default_model).is_some() {
            return self.default_selection(config);
        }
        let (provider, model) = self
            .providers
            .get(default_provider)
            .and_then(|p| p.models.first().map(|model| (default_provider, model)))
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
        let (provider, model, _) = config.default_reference()?;
        let scoped = self.scoped_selections(config)?;
        if !scoped.is_empty() {
            return Ok(scoped
                .iter()
                .find(|selection| selection.provider == provider && selection.model.id == model)
                .unwrap_or(&scoped[0])
                .clone());
        }
        self.select(config, provider, model, None)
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
                && self.auto_compact_token_limit != Some(0),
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
        for (effort, label) in &self.thinking_level_map {
            ensure!(
                THINKING_LEVELS.contains(&effort.as_str()),
                "Invalid thinking mapping key"
            );
            ensure!(
                label.as_ref().is_none_or(
                    |label| !label.trim().is_empty() && !label.chars().any(char::is_control)
                ),
                "Invalid thinking display label"
            );
        }
        ensure!(
            !self.levels().is_empty(),
            "Model has no supported thinking levels"
        );
        Ok(())
    }
    /// Supported protocol-neutral values, always ordered independently of display labels.
    pub fn levels(&self) -> Vec<String> {
        THINKING_LEVELS
            .into_iter()
            .filter(|level| self.reasoning || *level == "off")
            .filter(|level| {
                self.thinking_level_map.is_empty()
                    || self
                        .thinking_level_map
                        .get(*level)
                        .is_some_and(Option::is_some)
            })
            .map(String::from)
            .collect()
    }
    pub fn thinking_label<'a>(&'a self, thinking: &'a str) -> &'a str {
        self.thinking_level_map
            .get(thinking)
            .and_then(|label| label.as_deref())
            .unwrap_or(thinking)
    }
    pub fn effort<'a>(&self, thinking: &'a str) -> &'a str {
        thinking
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
/// Validate optional-task canonical effort values. `off` remains valid even if
/// a model does not expose it as a selectable level.
fn optional_thinking_level(model: &Model, effort: &str) -> Option<String> {
    if effort == "off" {
        return Some("off".into());
    }
    model
        .levels()
        .into_iter()
        .find(|level| model.effort(level) == effort)
}

/// Read one reference component, preserving separators inside angle brackets.
/// All textual model-reference entry points share this boundary/validation logic.
fn model_component(reference: &str) -> Result<(&str, &str)> {
    let (component, suffix) = if let Some(rest) = reference.strip_prefix('<') {
        rest.split_once('>')
            .context("Unclosed model reference component")?
    } else {
        reference.find('/').map_or((reference, ""), |index| {
            (&reference[..index], &reference[index..])
        })
    };
    validate_model_component(component)?;
    ensure!(
        suffix.is_empty() || suffix.starts_with('/'),
        "Invalid model reference separator"
    );
    Ok((component, suffix))
}

fn validate_model_component(component: &str) -> Result<()> {
    ensure!(
        !component.is_empty()
            && component == component.trim()
            && !component
                .chars()
                .any(|c| c.is_control() || c == '<' || c == '>'),
        "Invalid model reference component"
    );
    Ok(())
}

/// Parse an identity (no thinking suffix). Legacy unbracketed namespaced model
/// IDs remain supported here; bare model IDs are resolved by the caller.
pub(crate) fn model_identity(reference: &str) -> Result<(Option<&str>, &str)> {
    let (first, suffix) = model_component(reference.trim())?;
    let Some(rest) = suffix.strip_prefix('/') else {
        return Ok((None, first));
    };
    let model = if rest.starts_with('<') {
        let (model, suffix) = model_component(rest)?;
        ensure!(
            suffix.is_empty(),
            "Model identity must not include a thinking suffix"
        );
        model
    } else {
        validate_model_component(rest)?;
        rest
    };
    Ok((Some(first), model))
}

pub(crate) fn model_reference<'a>(
    reference: Option<&'a str>,
    field: &str,
) -> Result<Option<(&'a str, &'a str, &'a str)>> {
    let Some(reference) = reference.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let invalid = || {
        anyhow::anyhow!(
            "{field} must be provider/model[/thinkingLevel]; enclose providers or model IDs containing / in < >"
        )
    };
    let (provider, suffix) = model_component(reference).with_context(invalid)?;
    let rest = suffix.strip_prefix('/').ok_or_else(invalid)?;
    let (model, suffix) = model_component(rest).with_context(invalid)?;
    let thinking = suffix.strip_prefix('/').unwrap_or("off");
    validate_model_component(thinking).with_context(invalid)?;
    ensure!(
        !thinking.contains('/'),
        "{field} has an invalid model reference"
    );
    Ok(Some((provider, model, thinking)))
}

pub(crate) fn format_model_reference(
    provider: &str,
    model: &str,
    thinking: Option<&str>,
) -> String {
    let provider = if provider.contains('/') {
        format!("<{provider}>")
    } else {
        provider.to_owned()
    };
    let model = if model.contains('/') {
        format!("<{model}>")
    } else {
        model.to_owned()
    };
    let reference = format!("{provider}/{model}");
    match thinking {
        Some(thinking) => format!("{reference}/{thinking}"),
        None => reference,
    }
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
    crate::paths::home()
}

pub async fn load(home: &Path) -> Result<(Config, Models)> {
    load_documents(home, false).await
}

pub async fn reload(home: &Path) -> Result<(Config, Models)> {
    load_documents(home, true).await
}

async fn load_documents(home: &Path, reload: bool) -> Result<(Config, Models)> {
    let directory = home.join(".config/sparrow");
    let models_path = directory.join("models.json");
    // Provider configuration is explicit product state, not a bundled example.
    // Check it before creating even config.json so failed initialization is read-only.
    let bytes = match tokio::fs::read(&models_path).await {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            anyhow::bail!(
                "Missing model configuration in {}. Run sparrow in an interactive terminal to complete setup, or create models.json manually",
                models_path.display()
            );
        }
        Err(error) => return Err(error.into()),
    };
    let overrides: Value = decode_document(&models_path, &bytes)?;
    if let Some(pending) = overrides.get("setupPendingProvider") {
        let completed = pending
            .as_str()
            .filter(|name| !name.is_empty())
            .is_some_and(|name| {
                overrides["providers"][name]["models"]
                    .as_array()
                    .is_some_and(|models| !models.is_empty())
            });
        ensure!(
            completed,
            "Provider setup is incomplete. Open {} and complete the provider's models array before starting a session",
            models_path.display()
        );
    }
    let models = catalog_models(home, &overrides)?;
    let config_path = directory.join("config.json");
    let mut config: Config = document(&config_path, &Config::default(), false).await?;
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
    ensure!(
        config
            .default_thinking_levels
            .values()
            .all(|level| THINKING_LEVELS.contains(&level.as_str())),
        "defaultThinkingLevels must use built-in thinking levels"
    );
    for reference in config.default_thinking_levels.keys() {
        let (provider, _) =
            model_identity(reference).context("Invalid defaultThinkingLevels model reference")?;
        ensure!(
            provider.is_some(),
            "defaultThinkingLevels keys must include a provider"
        );
    }
    crate::core::permissions::validate(&config.permission)?;
    if let Some(search) = &config.search {
        search.validate()?;
    }
    // A completed manual setup chooses the user's first model, even when its
    // provider overlays a built-in catalog. Do not pick an inherited model or
    // overwrite a user's existing global selection.
    if !tokio::fs::try_exists(&config_path).await?
        && let Some(name) = overrides
            .get("setupPendingProvider")
            .and_then(Value::as_str)
    {
        let id = overrides["providers"][name]["models"][0]["id"]
            .as_str()
            .context("Pending setup model is missing an ID")?;
        let selected = models.select(&config, name, id, None)?;
        config.default_model = format_model_reference(name, id, Some(&selected.thinking));
    }
    // Resolve references consistently at startup and reload, without rewriting
    // files. Otherwise a successful reload could leave the next resume unusable.
    // Malformed documents, syntax and limits still fail rather than falling back.
    let default = models.fallback_selection(&config, None)?;
    config.default_model = format_model_reference(
        &default.provider,
        &default.model.id,
        Some(&default.thinking),
    );
    for (field, reference) in [
        ("auxiliaryModel", &mut config.auxiliary_model),
        ("defaultSubagentModel", &mut config.default_subagent_model),
    ] {
        if let Some((provider, model, requested)) = model_reference(reference.as_deref(), field)? {
            *reference = if let Some(model) = models.find(provider, model) {
                let thinking = if optional_thinking_level(model, requested).is_some() {
                    requested
                } else {
                    "off"
                };
                Some(format_model_reference(provider, &model.id, Some(thinking)))
            } else {
                // Do not silently bill an unrelated model for an optional task.
                None
            };
        }
    }
    if !reload && !tokio::fs::try_exists(&config_path).await? {
        // A manually supplied models.json may omit global settings. Persist the
        // resolved default rather than a reference to an unrelated provider.
        let mut builder = tokio::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        builder.mode(0o700);
        builder.create(&directory).await?;
        let _: Config = document(&config_path, &config, true).await?;
    }
    Ok((config, models))
}
pub(crate) fn catalog_models(home: &Path, overrides: &Value) -> Result<Models> {
    let mut models = super::model_catalog::compose(overrides)?;
    for provider in models.providers.values_mut() {
        if provider.api == "openai-codex-responses" && provider.auth_path.is_none() {
            provider.auth_path = Some(super::auth::path(home));
        }
        super::provider_registry::validate(provider.rig_provider.as_deref(), &provider.api)?;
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
    decode_document(path, &bytes)
}

fn decode_document<T: serde::de::DeserializeOwned>(path: &Path, bytes: &[u8]) -> Result<T> {
    let value: Value = serde_json::from_slice(bytes)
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

    #[test]
    fn default_pwsh_permissions_do_not_replace_explicit_policies() {
        let defaults = Config::default().permission;
        let omitted: Config = serde_json::from_value(json!({})).unwrap();
        assert_eq!(omitted.permission, defaults);
        assert_eq!(defaults["*"], "ask");
        assert_eq!(defaults["pwsh"]["*"], "ask");

        // Manual examples stay in sync with the runtime's read-only allows.
        for example in [
            include_str!("../../assets/config.example.json"),
            include_str!("../../tests/fixtures/config.json"),
        ] {
            let example: Value = serde_json::from_str(example).unwrap();
            for (command, state) in defaults["pwsh"].as_object().unwrap() {
                assert_eq!(&example["permission"]["pwsh"][command], state, "{command}");
            }
        }

        for permission in [
            json!({"*": "ask"}),
            json!({"*": "deny"}),
            json!({"pwsh": {"*": "ask", "Get-ChildItem *": "deny"}}),
        ] {
            let explicit: Config =
                serde_json::from_value(json!({"permission": permission})).unwrap();
            assert_eq!(explicit.permission, permission);
        }
    }

    #[tokio::test]
    async fn pending_manual_setup_never_falls_back_to_builtin_codex() {
        let home = super::super::test_support::configured_home();
        let path = home.path().join(".config/sparrow/models.json");
        let original: Value =
            serde_json::from_slice(&tokio::fs::read(&path).await.unwrap()).unwrap();
        let mut pending = json!({
            "setupPendingProvider": "z-custom",
            "providers": {"z-custom": original["providers"]["deepseek"].clone()}
        });
        pending["providers"]["z-custom"]["models"] = json!([]);
        tokio::fs::write(&path, serde_json::to_vec(&pending).unwrap())
            .await
            .unwrap();
        assert!(
            load(home.path())
                .await
                .unwrap_err()
                .to_string()
                .contains("setup is incomplete")
        );
        assert!(reload(home.path()).await.is_err());
        assert!(!home.path().join(".config/sparrow/config.json").exists());
        pending["providers"]["z-custom"]["models"] =
            original["providers"]["deepseek"]["models"].clone();
        let bytes = serde_json::to_vec(&pending).unwrap();
        tokio::fs::write(&path, &bytes).await.unwrap();
        let (config, _) = load(home.path()).await.unwrap();
        assert!(config.default_model.starts_with("z-custom/"));
        assert_eq!(tokio::fs::read(&path).await.unwrap(), bytes);
    }

    #[tokio::test]
    async fn completed_manual_codex_overlay_selects_user_model_not_inherited_catalog() {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().join(".config/sparrow");
        tokio::fs::create_dir_all(&directory).await.unwrap();
        let mut provider = super::super::model_catalog::builtin();
        provider.models.truncate(1);
        provider.models[0].id = "my-custom-model".into();
        let name = super::super::auth::PROVIDER;
        let document = json!({"setupPendingProvider": name, "providers": {name: provider}});
        tokio::fs::write(
            directory.join("models.json"),
            serde_json::to_vec(&document).unwrap(),
        )
        .await
        .unwrap();
        let (config, _) = load(home.path()).await.unwrap();
        assert!(
            config
                .default_model
                .starts_with(&format!("{name}/my-custom-model/"))
        );
    }

    #[tokio::test]
    async fn missing_models_requires_setup_without_creating_or_rewriting_configuration() {
        let home = tempfile::tempdir().unwrap();
        for result in [load(home.path()).await, reload(home.path()).await] {
            let error = result.unwrap_err().to_string();
            assert!(error.contains("Missing model configuration"), "{error}");
            assert!(error.contains("complete setup"), "{error}");
            assert!(!home.path().join(".config").exists());
        }

        let directory = home.path().join(".config/sparrow");
        tokio::fs::create_dir_all(&directory).await.unwrap();
        let bytes = br#"{ "permission": {"*":"deny"}, "defaultModel":"custom/model/off" }"#;
        tokio::fs::write(directory.join("config.json"), bytes)
            .await
            .unwrap();
        for result in [load(home.path()).await, reload(home.path()).await] {
            assert!(result.unwrap_err().to_string().contains("complete setup"));
            assert_eq!(
                tokio::fs::read(directory.join("config.json"))
                    .await
                    .unwrap(),
                bytes
            );
            assert!(!directory.join("models.json").exists());
        }
    }

    #[tokio::test]
    async fn removed_or_malformed_models_never_fall_back_to_an_example() {
        let home = super::super::test_support::configured_home();
        load(home.path()).await.unwrap();
        let directory = home.path().join(".config/sparrow");
        let config = tokio::fs::read(directory.join("config.json"))
            .await
            .unwrap();
        tokio::fs::remove_file(directory.join("models.json"))
            .await
            .unwrap();
        assert!(load(home.path()).await.is_err());
        assert!(reload(home.path()).await.is_err());
        assert!(!directory.join("models.json").exists());
        tokio::fs::write(directory.join("models.json"), b"{")
            .await
            .unwrap();
        assert!(load(home.path()).await.is_err());
        assert!(reload(home.path()).await.is_err());
        assert_eq!(
            tokio::fs::read(directory.join("models.json"))
                .await
                .unwrap(),
            b"{"
        );
        assert_eq!(
            tokio::fs::read(directory.join("config.json"))
                .await
                .unwrap(),
            config
        );
    }

    #[tokio::test]
    async fn missing_global_config_uses_the_explicit_catalog_and_reload_stays_read_only() {
        let home = super::super::test_support::configured_home();
        let directory = home.path().join(".config/sparrow");
        let models_bytes = serde_json::to_vec(&responses_models()).unwrap();
        tokio::fs::write(directory.join("models.json"), &models_bytes)
            .await
            .unwrap();
        let (reloaded, _) = reload(home.path()).await.unwrap();
        assert_eq!(reloaded.default_model, "openai-responses/gpt-5/minimal");
        assert!(!directory.join("config.json").exists());
        let (loaded, models) = load(home.path()).await.unwrap();
        assert!(!models.providers.contains_key("deepseek"));
        let persisted: Config = serde_json::from_slice(
            &tokio::fs::read(directory.join("config.json"))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(loaded.default_model, reloaded.default_model);
        assert_eq!(persisted.default_model, loaded.default_model);
        assert_eq!(
            tokio::fs::read(directory.join("models.json"))
                .await
                .unwrap(),
            models_bytes
        );
    }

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
        let home = super::super::test_support::configured_home();
        load(home.path()).await.unwrap();
        let file = home.path().join(".config/sparrow/models.json");
        for (kind, api) in [
            ("unknown", "openai-completions"),
            ("chatgpt", "openai-completions"),
            ("deepseek", "openai-responses"),
            ("openai", "openai-codex-responses"),
            ("anthropic", "openai-completions"),
            ("gemini", "openai-completions"),
        ] {
            let bytes = serde_json::to_vec(&serde_json::json!({"providers":{"example":{"rigProvider":kind,"api":api,"baseUrl":"http://localhost/v1","models":[]}}})).unwrap();
            tokio::fs::write(&file, &bytes).await.unwrap();
            assert!(load(home.path()).await.is_err());
            assert_eq!(tokio::fs::read(&file).await.unwrap(), bytes);
        }
    }

    #[test]
    fn accepts_registered_sdk_openai_dialect() {
        let home = tempfile::tempdir().unwrap();
        let overrides = json!({
            "providers": {
                "groq-provider": {
                    "rigProvider": "groq",
                    "api": "openai-completions",
                    "baseUrl": "https://api.groq.com/openai/v1",
                    "apiKey": "$GROQ_API_KEY",
                    "models": [{
                        "id": "llama-3.3-70b",
                        "name": "Llama 3.3 70B",
                        "reasoning": false,
                        "contextWindow": 128000,
                        "maxTokens": 8192
                    }]
                }
            }
        });
        let models = catalog_models(home.path(), &overrides).unwrap();
        assert!(models.providers.contains_key("groq-provider"));
    }

    #[test]
    fn compaction_mode_is_no_longer_a_config_field() {
        let config: CompactionConfig =
            serde_json::from_value(json!({"mode":"remote", "summaryMaxTokens":4096})).unwrap();
        assert_eq!(config.summary_max_tokens, 4096);
        assert!(serde_json::to_value(config).unwrap().get("mode").is_none());
    }

    #[tokio::test]
    async fn loads_explicit_models_and_validates_selection() {
        let home = super::super::test_support::configured_home();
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
        assert_eq!(config.default_model, "deepseek/deepseek-flash/off");
        assert_eq!(config.permission_timeout_ms, 180_000);
        assert_eq!(config.agent.request_timeout_ms, 120_000);
        assert_eq!(config.agent.stream_idle_timeout_ms, 300_000);
        assert_eq!(config.auxiliary_model, None);
        assert_eq!(config.default_subagent_model, None);
        let serialized = serde_json::to_value(&config).unwrap();
        assert!(serialized.get("defaultProvider").is_none());
        assert!(serialized.get("defaultThinkingLevel").is_none());
        assert!(serialized.get("subagentThinkingLevel").is_none());
        assert!(serialized.get("subagentModel").is_none());
        assert_eq!(serialized["defaultModel"], "deepseek/deepseek-flash/off");
        assert!(serialized["defaultSubagentModel"].is_null());
        assert!(config.images.auto_resize);
        assert!(serialized["auxiliaryModel"].is_null());
        assert_eq!(serialized["permissionTimeoutMs"], 180_000);
        for name in ["config.json", "models.json"] {
            let bytes = tokio::fs::read(home.path().join(".config/sparrow").join(name))
                .await
                .unwrap();
            let value: Value = serde_json::from_slice(&bytes).unwrap();
            assert!(value.get("version").is_none());
        }
        let file = home.path().join(".config/sparrow/config.json");
        tokio::fs::write(&file, br#"{"defaultModel":"deepseek/missing"}"#)
            .await
            .unwrap();
        let (config, models) = load(home.path()).await.unwrap();
        assert_eq!(
            models.default_selection(&config).unwrap().model.id,
            "deepseek-flash"
        );
        assert_eq!(
            tokio::fs::read(&file).await.unwrap(),
            br#"{"defaultModel":"deepseek/missing"}"#
        );
    }
    #[tokio::test]
    async fn gpt5_template_selects_and_encodes_only_supported_reasoning_efforts() {
        let home = super::super::test_support::configured_home();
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
        let home = super::super::test_support::configured_home();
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
        let home = super::super::test_support::configured_home();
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
        let home = super::super::test_support::configured_home();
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
        let home = super::super::test_support::configured_home();
        let (mut config, mut models) = load(home.path()).await.unwrap();
        config.default_model = "deepseek/deepseek-flash/high".into();
        config
            .default_thinking_levels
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
        let home = super::super::test_support::configured_home();
        let (mut config, mut models) = load(home.path()).await.unwrap();
        config.default_model = "deepseek/deepseek-flash/high".into();
        config
            .default_thinking_levels
            .insert("deepseek/deepseek-flash".into(), "max".into());
        for reference in [None, Some(""), Some("  ")] {
            config.default_subagent_model = reference.map(String::from);
            assert!(models.subagent_selection(&config).unwrap().is_none());
        }
        for (reference, thinking) in [
            ("deepseek/deepseek-flash", "off"),
            ("deepseek/deepseek-flash/off", "off"),
            ("deepseek/deepseek-flash/medium", "medium"),
        ] {
            config.default_subagent_model = Some(reference.into());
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
            config.default_subagent_model = Some(reference.into());
            assert!(
                models.subagent_selection(&config).is_err(),
                "accepted {reference}"
            );
        }
        models.providers.get_mut("deepseek").unwrap().models[0].reasoning = false;
        config.default_subagent_model = Some("deepseek/deepseek-flash/medium".into());
        assert!(models.subagent_selection(&config).is_err());
        for reference in ["deepseek/deepseek-flash", "deepseek/deepseek-flash/off"] {
            config.default_subagent_model = Some(reference.into());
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
    async fn default_subagent_model_is_optional_and_validated_on_load_and_reload() {
        let home = super::super::test_support::configured_home();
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
            let bytes = serde_json::to_vec(&json!({"defaultSubagentModel": value})).unwrap();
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
            let bytes = serde_json::to_vec(&json!({"defaultSubagentModel": value})).unwrap();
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
                json!({"off":"Thinking off", "high":"Thinking on"}),
                vec![
                    ("high", Some("Thinking on")),
                    ("off", Some("Thinking off")),
                    ("Thinking on", None),
                    ("Thinking off", None),
                    ("low", None),
                ],
            ),
            (
                true,
                json!({"off":"Thinking off", "high":"Thinking on", "low":null}),
                vec![("high", Some("Thinking on")), ("low", None)],
            ),
            (
                true,
                json!({"off":"Thinking off", "high":null}),
                vec![("high", None), ("off", Some("Thinking off"))],
            ),
            (
                false,
                json!({"off":"Thinking off", "high":"Thinking on"}),
                vec![
                    ("high", None),
                    ("Thinking on", None),
                    ("off", Some("Thinking off")),
                ],
            ),
            (
                true,
                json!({"high":"Thinking on"}),
                vec![("high", Some("Thinking on")), ("off", None)],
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
            (false, json!({}), vec![("high", None), ("off", None)]),
        ] {
            let mut document = responses_models();
            let model = &mut document["providers"]["openai-responses"]["models"][0];
            model["reasoning"] = json!(reasoning);
            model["thinkingLevelMap"] = mapping.clone();
            let models = catalog_models(home.path(), &document).unwrap();
            for field in ["auxiliaryModel", "defaultSubagentModel"] {
                for (requested, expected_label) in &cases {
                    let reference = format!("openai-responses/gpt-5/{requested}");
                    let config: Config = serde_json::from_value(json!({
                        field: reference,
                        "defaultModel":"openai-responses/gpt-5/max",
                        "defaultThinkingLevels":{"openai-responses/gpt-5":"high"}
                    }))
                    .unwrap();
                    let selected = if field == "auxiliaryModel" {
                        models.auxiliary_selection(&config)
                    } else {
                        models.subagent_selection(&config)
                    };
                    let context =
                        format!("{field}: {requested}, reasoning={reasoning}, map={mapping}");
                    if let Some(label) = expected_label {
                        let selected = selected.expect(&context).unwrap();
                        assert_eq!(selected.provider, "openai-responses", "{context}");
                        assert_eq!(selected.model.id, "gpt-5", "{context}");
                        assert_eq!(selected.thinking, *requested, "{context}");
                        assert_eq!(
                            selected.model.thinking_label(&selected.thinking),
                            *label,
                            "{context}"
                        );
                        assert_eq!(
                            selected.model.effort(&selected.thinking),
                            *requested,
                            "{context}"
                        );
                    } else if *requested == "off" && expected_label.is_none() {
                        // "off" is always valid for optional selection even if unmapped/null-labeled
                        let selected = selected.expect(&context).unwrap();
                        assert_eq!(selected.provider, "openai-responses", "{context}");
                        assert_eq!(selected.model.id, "gpt-5", "{context}");
                        assert_eq!(selected.thinking, "off", "{context}");
                        assert_eq!(
                            selected.model.effort(&selected.thinking),
                            "off",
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
                            config.default_subagent_model.as_deref()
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
        let home = super::super::test_support::configured_home();
        load(home.path()).await.unwrap();
        let directory = home.path().join(".config/sparrow");
        let path = directory.join("config.json");
        let models_path = directory.join("models.json");
        for reasoning in [true, false] {
            let mut document = responses_models();
            let model = &mut document["providers"]["openai-responses"]["models"][0];
            model["reasoning"] = json!(reasoning);
            model["thinkingLevelMap"] = json!({
                "off":"Thinking off", "high":"Thinking on", "low":null
            });
            let models_bytes = serde_json::to_vec(&document).unwrap();
            tokio::fs::write(&models_path, &models_bytes).await.unwrap();
            for field in ["auxiliaryModel", "defaultSubagentModel"] {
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
                        "Thinking off"
                    };
                    let bytes = serde_json::to_vec(&json!({
                        field: format!("openai-responses/gpt-5/{requested}"),
                        "defaultModel":"openai-responses/gpt-5/high",
                        "defaultThinkingLevels":{"openai-responses/gpt-5":"high"}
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
                        assert_eq!(selected.thinking, expected_effort, "{context}");
                        assert_eq!(
                            selected.model.thinking_label(&selected.thinking),
                            expected_label,
                            "{context}"
                        );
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
        let home = super::super::test_support::configured_home();
        load(home.path()).await.unwrap();
        let path = home.path().join(".config/sparrow/config.json");
        for field in ["auxiliaryModel", "defaultSubagentModel"] {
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
                            &config.default_subagent_model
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
        let home = super::super::test_support::configured_home();
        let (_, mut models) = load(home.path()).await.unwrap();
        models.providers.get_mut("deepseek").unwrap().models[0].reasoning = false;
        let models_path = home.path().join(".config/sparrow/models.json");
        let models_bytes = serde_json::to_vec(&models).unwrap();
        tokio::fs::write(&models_path, &models_bytes).await.unwrap();
        let path = home.path().join(".config/sparrow/config.json");
        for field in ["auxiliaryModel", "defaultSubagentModel"] {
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
        let home = super::super::test_support::configured_home();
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
        let home = super::super::test_support::configured_home();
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
        let home = super::super::test_support::configured_home();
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
        let home = super::super::test_support::configured_home();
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
    fn model_reference_and_format_model_reference_handle_escaped_slashes() {
        assert_eq!(
            model_reference(Some("openai/gpt-4o"), "defaultModel").unwrap(),
            Some(("openai", "gpt-4o", "off"))
        );
        assert_eq!(
            model_reference(Some("openai/gpt-4o/high"), "defaultModel").unwrap(),
            Some(("openai", "gpt-4o", "high"))
        );
        assert_eq!(
            model_reference(
                Some("openai/<meta-llama/Llama-3-70b-instruct>"),
                "defaultModel"
            )
            .unwrap(),
            Some(("openai", "meta-llama/Llama-3-70b-instruct", "off"))
        );
        assert_eq!(
            model_reference(
                Some("openai/<meta-llama/Llama-3-70b-instruct>/high"),
                "defaultModel"
            )
            .unwrap(),
            Some(("openai", "meta-llama/Llama-3-70b-instruct", "high"))
        );
        assert_eq!(
            format_model_reference("openai", "gpt-4o", None),
            "openai/gpt-4o"
        );
        assert_eq!(
            format_model_reference("openai", "gpt-4o", Some("high")),
            "openai/gpt-4o/high"
        );
        assert_eq!(
            format_model_reference("openai", "meta-llama/Llama-3-70b-instruct", None),
            "openai/<meta-llama/Llama-3-70b-instruct>"
        );
        assert_eq!(
            format_model_reference("openai", "meta-llama/Llama-3-70b-instruct", Some("high")),
            "openai/<meta-llama/Llama-3-70b-instruct>/high"
        );
    }

    #[test]
    fn model_references_round_trip_bracketed_providers_and_literal_percent_sequences() {
        for provider in [
            "openai",
            "provider/name",
            "provider%2Fname",
            "provider%/name",
        ] {
            for model in ["plain", "org/model"] {
                for thinking in [None, Some("high")] {
                    let reference = format_model_reference(provider, model, thinking);
                    assert_eq!(
                        model_reference(Some(&reference), "defaultModel").unwrap(),
                        Some((provider, model, thinking.unwrap_or("off"))),
                        "{reference}"
                    );
                }
            }
        }
        assert_eq!(
            format_model_reference("provider/name", "org/model", Some("high")),
            "<provider/name>/<org/model>/high"
        );
        assert_eq!(
            model_reference(Some("<openai>/plain"), "defaultModel").unwrap(),
            Some(("openai", "plain", "off"))
        );
    }

    #[test]
    fn model_identities_share_bracket_parsing_and_keep_legacy_namespaced_ids() {
        for (reference, provider, model) in [
            ("plain", None, "plain"),
            ("<org/model>", None, "org/model"),
            ("provider/plain", Some("provider"), "plain"),
            ("provider/org/model", Some("provider"), "org/model"),
            ("provider/<org/model>", Some("provider"), "org/model"),
            (
                "<provider/name>/<org/model>",
                Some("provider/name"),
                "org/model",
            ),
            (
                "<provider%2Fname>/<org/model>",
                Some("provider%2Fname"),
                "org/model",
            ),
            ("<provider>/<plain>", Some("provider"), "plain"),
        ] {
            assert_eq!(
                model_identity(reference).unwrap(),
                (provider, model),
                "{reference}"
            );
        }
        for reference in [
            "",
            "<>",
            "<provider/name",
            "provider/<org/model",
            "provider/<org/model>/high",
            "provider/<id>junk",
            "provider/",
            "provider/id>",
        ] {
            assert!(model_identity(reference).is_err(), "accepted {reference}");
        }
    }

    #[test]
    fn thinking_overrides_resolve_bracketed_and_legacy_model_identities() {
        for reference in ["p/org/model", "p/<org/model>", "<p>/<org/model>"] {
            let config = Config {
                default_thinking_levels: BTreeMap::from([(reference.into(), "max".into())]),
                ..Config::default()
            };
            assert_eq!(config.model_thinking_level("p", "org/model"), Some("max"));
        }
        let config = Config {
            default_thinking_levels: BTreeMap::from([
                ("<provider/name>/<org/model>".into(), "high".into()),
                ("<provider%2Fname>/<org/model>".into(), "low".into()),
                ("provider/name/org/model".into(), "max".into()),
            ]),
            ..Config::default()
        };
        assert_eq!(
            config.model_thinking_level("provider/name", "org/model"),
            Some("high")
        );
        assert_eq!(
            config.model_thinking_level("provider%2Fname", "org/model"),
            Some("low")
        );
        assert_eq!(
            config.model_thinking_level("provider", "name/org/model"),
            Some("max")
        );
    }

    #[tokio::test]
    async fn bracketed_model_identities_load_reload_without_rewriting_documents() {
        let home = super::super::test_support::configured_home();
        load(home.path()).await.unwrap();
        let directory = home.path().join(".config/sparrow");
        let models_bytes = serde_json::to_vec(&json!({"providers":{
            "magpie": {"api":"openai-completions", "baseUrl":"http://localhost/v1", "models":[
                {"id":"antigravity/gemini", "name":"Gemini", "reasoning":true, "contextWindow":100000, "maxTokens":4096},
                {"id":"deepseek/flash", "name":"DeepSeek", "reasoning":true, "contextWindow":100000, "maxTokens":4096}
            ]},
            "provider/name": {"api":"openai-completions", "baseUrl":"http://localhost/v1", "models":[
                {"id":"org/model", "name":"Model", "reasoning":true, "contextWindow":100000, "maxTokens":4096}
            ]}
        }})).unwrap();
        tokio::fs::write(directory.join("models.json"), &models_bytes)
            .await
            .unwrap();
        let bytes = serde_json::to_vec(&json!({
            "defaultModel":"magpie/<antigravity/gemini>/high",
            "defaultSubagentModel":"magpie/<antigravity/gemini>/high",
            "auxiliaryModel":"<provider/name>/<org/model>/low",
            "enabledModels":["magpie/<antigravity/gemini>", "magpie/<deepseek/flash>", "<provider/name>/<org/model>"],
            "defaultThinkingLevels":{
                "magpie/<deepseek/flash>":"max",
                "<provider/name>/<org/model>":"low"
            }
        })).unwrap();
        tokio::fs::write(directory.join("config.json"), &bytes)
            .await
            .unwrap();
        for (config, models) in [
            load(home.path()).await.unwrap(),
            reload(home.path()).await.unwrap(),
        ] {
            let default = models.default_selection(&config).unwrap();
            assert_eq!(
                (
                    default.provider.as_str(),
                    default.model.id.as_str(),
                    default.thinking.as_str()
                ),
                ("magpie", "antigravity/gemini", "high")
            );
            let scoped = models.scoped_selections(&config).unwrap();
            assert_eq!(scoped.len(), 3);
            assert_eq!(scoped[1].thinking, "max");
            assert_eq!(scoped[2].thinking, "low");
            assert_eq!(
                models
                    .subagent_selection(&config)
                    .unwrap()
                    .unwrap()
                    .thinking,
                "high"
            );
            assert_eq!(
                models
                    .auxiliary_selection(&config)
                    .unwrap()
                    .unwrap()
                    .thinking,
                "low"
            );
        }
        assert_eq!(
            tokio::fs::read(directory.join("config.json"))
                .await
                .unwrap(),
            bytes
        );
        assert_eq!(
            tokio::fs::read(directory.join("models.json"))
                .await
                .unwrap(),
            models_bytes
        );
        for reference in [
            "magpie/<deepseek/flash",
            "magpie/<deepseek/flash>/high",
            "<missing/model>",
            "bare",
        ] {
            let invalid =
                serde_json::to_vec(&json!({"defaultThinkingLevels":{reference:"high"}})).unwrap();
            tokio::fs::write(directory.join("config.json"), &invalid)
                .await
                .unwrap();
            assert!(load(home.path()).await.is_err(), "accepted {reference}");
            assert!(reload(home.path()).await.is_err(), "accepted {reference}");
        }
    }

    #[tokio::test]
    async fn default_merged_reference_serialization_omits_old_fields() {
        let home = super::super::test_support::configured_home();
        let (config, _) = load(home.path()).await.unwrap();
        let serialized = serde_json::to_value(&config).unwrap();
        assert!(serialized.get("defaultProvider").is_none());
        assert!(serialized.get("defaultThinkingLevel").is_none());
        assert!(serialized.get("subagentThinkingLevel").is_none());
        assert!(serialized.get("subagentModel").is_none());
        assert_eq!(serialized["defaultModel"], "deepseek/deepseek-flash/off");
        assert!(serialized["defaultSubagentModel"].is_null());
        assert!(serialized["auxiliaryModel"].is_null());
    }

    #[tokio::test]
    async fn escaped_slash_model_references_load_reload_and_round_trip() {
        let home = super::super::test_support::configured_home();
        load(home.path()).await.unwrap();
        let models_path = home.path().join(".config/sparrow/models.json");
        let config_path = home.path().join(".config/sparrow/config.json");

        let mut doc = responses_models();
        let mut model_with_slash = doc["providers"]["openai-responses"]["models"][0].clone();
        model_with_slash["id"] = json!("meta-llama/Llama-3");
        model_with_slash["name"] = json!("Llama-3");
        doc["providers"]["openai-responses"]["models"]
            .as_array_mut()
            .unwrap()
            .push(model_with_slash);
        tokio::fs::write(&models_path, serde_json::to_vec(&doc).unwrap())
            .await
            .unwrap();

        let cfg = json!({
            "defaultModel": "openai-responses/<meta-llama/Llama-3>/high",
            "defaultSubagentModel": "openai-responses/<meta-llama/Llama-3>",
            "auxiliaryModel": "openai-responses/<meta-llama/Llama-3>/low"
        });
        tokio::fs::write(&config_path, serde_json::to_vec(&cfg).unwrap())
            .await
            .unwrap();

        for (config, models) in [
            load(home.path()).await.unwrap(),
            reload(home.path()).await.unwrap(),
        ] {
            assert_eq!(
                config.default_model,
                "openai-responses/<meta-llama/Llama-3>/high"
            );
            assert_eq!(
                config.default_subagent_model,
                Some("openai-responses/<meta-llama/Llama-3>/off".into())
            );
            assert_eq!(
                config.auxiliary_model,
                Some("openai-responses/<meta-llama/Llama-3>/low".into())
            );

            let def_sel = models.default_selection(&config).unwrap();
            assert_eq!(def_sel.provider, "openai-responses");
            assert_eq!(def_sel.model.id, "meta-llama/Llama-3");
            assert_eq!(def_sel.thinking, "high");

            let sub_sel = models.subagent_selection(&config).unwrap().unwrap();
            assert_eq!(sub_sel.provider, "openai-responses");
            assert_eq!(sub_sel.model.id, "meta-llama/Llama-3");
            assert_eq!(sub_sel.thinking, "off");

            let aux_sel = models.auxiliary_selection(&config).unwrap().unwrap();
            assert_eq!(aux_sel.provider, "openai-responses");
            assert_eq!(aux_sel.model.id, "meta-llama/Llama-3");
            assert_eq!(aux_sel.thinking, "low");
        }
    }

    #[tokio::test]
    async fn slash_provider_references_load_reload_and_normalize_scoped_defaults() {
        let home = super::super::test_support::configured_home();
        load(home.path()).await.unwrap();
        let directory = home.path().join(".config/sparrow");
        let mut provider = responses_models()["providers"]["openai-responses"].clone();
        provider["models"][0]["id"] = json!("org/model");
        tokio::fs::write(
            directory.join("models.json"),
            serde_json::to_vec(&json!({"providers":{"provider/name":provider}})).unwrap(),
        )
        .await
        .unwrap();

        for scoped in [false, true] {
            let config = json!({
                "defaultModel": "<provider/name>/<org/model>/high",
                "defaultSubagentModel": "<provider/name>/<org/model>",
                "auxiliaryModel": "<provider/name>/<org/model>/low",
                "enabledModels": if scoped { vec!["provider/name/org/model"] } else { vec![] }
            });
            let bytes = serde_json::to_vec(&config).unwrap();
            tokio::fs::write(directory.join("config.json"), &bytes)
                .await
                .unwrap();
            for (config, models) in [
                load(home.path()).await.unwrap(),
                reload(home.path()).await.unwrap(),
            ] {
                assert_eq!(config.default_model, "<provider/name>/<org/model>/high");
                for (selection, thinking) in [
                    (models.default_selection(&config).unwrap(), "high"),
                    (models.subagent_selection(&config).unwrap().unwrap(), "off"),
                    (models.auxiliary_selection(&config).unwrap().unwrap(), "low"),
                ] {
                    assert_eq!(selection.provider, "provider/name");
                    assert_eq!(selection.model.id, "org/model");
                    assert_eq!(selection.thinking, thinking);
                }
                assert_eq!(
                    config.default_subagent_model.as_deref(),
                    Some("<provider/name>/<org/model>/off")
                );
                assert_eq!(
                    config.auxiliary_model.as_deref(),
                    Some("<provider/name>/<org/model>/low")
                );
            }
            assert_eq!(
                tokio::fs::read(directory.join("config.json"))
                    .await
                    .unwrap(),
                bytes
            );
        }
    }

    #[tokio::test]
    async fn malformed_bracket_references_and_default_model_rejected() {
        let home = super::super::test_support::configured_home();
        load(home.path()).await.unwrap();
        let path = home.path().join(".config/sparrow/config.json");

        for field in ["defaultModel", "defaultSubagentModel", "auxiliaryModel"] {
            for malformed in [
                "openai/<model",
                "openai/model>",
                "openai/<model>>",
                "openai/<<model>",
                "openai/<model>extra",
                "openai/<model>/high/extra",
                "openai/<model>/",
                "<openai/model",
                "<<openai>>/model",
                "<openai>extra/model",
                "<>/model",
                "<openai>/",
                "<openai>/model/high/extra",
            ] {
                let bytes = serde_json::to_vec(&json!({field: malformed})).unwrap();
                tokio::fs::write(&path, &bytes).await.unwrap();
                assert!(
                    load(home.path()).await.is_err(),
                    "accepted {field}: {malformed}"
                );
                assert!(
                    reload(home.path()).await.is_err(),
                    "accepted {field}: {malformed}"
                );
            }
        }

        for malformed in [
            "",
            "   ",
            "missing",
            "deepseek",
            "deepseek/",
            "/deepseek-flash",
            "deepseek/deepseek-flash/extra/thinking",
        ] {
            let bytes = serde_json::to_vec(&json!({"defaultModel": malformed})).unwrap();
            tokio::fs::write(&path, &bytes).await.unwrap();
            assert!(
                load(home.path()).await.is_err(),
                "accepted defaultModel: {malformed}"
            );
            assert!(
                reload(home.path()).await.is_err(),
                "accepted defaultModel: {malformed}"
            );
        }
    }

    #[tokio::test]
    async fn default_thinking_levels_canonical_selection_and_validation() {
        let home = super::super::test_support::configured_home();
        load(home.path()).await.unwrap();
        let config_path = home.path().join(".config/sparrow/config.json");

        // Invalid non-canonical thinking level in defaultThinkingLevels rejected on load
        for invalid in ["unknown", "Thinking on", "off-label", "HIGH"] {
            let bytes = serde_json::to_vec(&json!({
                "defaultThinkingLevels": {"deepseek/deepseek-flash": invalid}
            }))
            .unwrap();
            tokio::fs::write(&config_path, &bytes).await.unwrap();
            assert!(
                load(home.path()).await.is_err(),
                "accepted noncanonical level: {invalid}"
            );
            assert!(
                reload(home.path()).await.is_err(),
                "accepted noncanonical level: {invalid}"
            );
        }

        // Canonical thinking level in defaultThinkingLevels overrides selection
        let valid = serde_json::to_vec(&json!({
            "defaultThinkingLevels": {"deepseek/deepseek-flash": "high"}
        }))
        .unwrap();
        tokio::fs::write(&config_path, &valid).await.unwrap();
        let (config, models) = load(home.path()).await.unwrap();
        assert_eq!(
            config
                .default_thinking_levels
                .get("deepseek/deepseek-flash"),
            Some(&"high".to_string())
        );
        let selected = models
            .select(&config, "deepseek", "deepseek-flash", None)
            .unwrap();
        assert_eq!(selected.thinking, "high");
        let serialized = serde_json::to_value(&config).unwrap();
        assert_eq!(
            serialized["defaultThinkingLevels"]["deepseek/deepseek-flash"],
            "high"
        );
        assert!(serialized.get("modelThinkingLevels").is_none());
        let (reloaded, models) = reload(home.path()).await.unwrap();
        assert_eq!(
            models.default_selection(&reloaded).unwrap().thinking,
            "high"
        );

        // Invalid display labels in models.json thinkingLevelMap rejected on load
        let models_path = home.path().join(".config/sparrow/models.json");
        for invalid_label in ["", "   ", "\n", "\t"] {
            let mut doc = responses_models();
            doc["providers"]["openai-responses"]["models"][0]["thinkingLevelMap"] = json!({
                "high": invalid_label
            });
            tokio::fs::write(&models_path, serde_json::to_vec(&doc).unwrap())
                .await
                .unwrap();
            assert!(
                load(home.path()).await.is_err(),
                "accepted invalid display label: {invalid_label:?}"
            );
            assert!(
                reload(home.path()).await.is_err(),
                "accepted invalid display label: {invalid_label:?}"
            );
        }

        // Non-canonical key in models.json thinkingLevelMap rejected on load
        let mut doc = responses_models();
        doc["providers"]["openai-responses"]["models"][0]["thinkingLevelMap"] = json!({
            "noncanonical": "label"
        });
        tokio::fs::write(&models_path, serde_json::to_vec(&doc).unwrap())
            .await
            .unwrap();
        assert!(
            load(home.path()).await.is_err(),
            "accepted noncanonical thinkingLevelMap key"
        );
        assert!(
            reload(home.path()).await.is_err(),
            "accepted noncanonical thinkingLevelMap key"
        );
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
