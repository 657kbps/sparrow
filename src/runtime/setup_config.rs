//! First-run configuration wizard backend.
//!
//! Provides model discovery, provider and config generation, and atomic
//! persistence for Sparrow's initial setup.

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
    time::Duration,
};

use crate::core::{
    config::{
        Config, Model, Provider, catalog_models, credential, format_model_reference, model_identity,
    },
    provider_registry::{self, Protocol},
};
use rig_core::providers::registry::ProviderConfig;

const DISCOVERY_BODY_LIMIT: usize = 4 * 1024 * 1024;
const MAX_DISCOVERY_MODELS: usize = 1024;
const MAX_DISCOVERY_PAGES: usize = 32;

/// Returns true when `models.json` is missing, indicating setup is needed.
/// An existing `models.json` skips the wizard even if `config.json` is absent.
pub(super) async fn needed(home: &Path) -> Result<bool> {
    let models_path = home.join(".config/sparrow/models.json");
    match tokio::fs::symlink_metadata(&models_path).await {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e.into()),
    }
}

/// Validates and constructs a Provider definition for first-run setup.
///
/// Supported APIs: `openai-completions`, `openai-responses`, and `anthropic-messages`.
/// Dialect defaults to `Some("openai")` for OpenAI APIs and `Some("anthropic")` for Anthropic.
/// Empty API key is normalized to `None`; non-empty keys are validated as
/// environment variable references (`$VAR` or `${VAR}`) or non-control literals.
pub(super) fn provider(name: &str, base_url: &str, api: &str, api_key: &str) -> Result<Provider> {
    ensure!(
        !name.is_empty()
            && name == name.trim()
            && !name.chars().any(|c| c.is_control() || c == '<' || c == '>'),
        "Invalid provider name: must be non-empty, trimmed, and without control characters or angle brackets"
    );
    let reference = format_model_reference(name, "test", None);
    let (parsed_provider, _) = model_identity(&reference)
        .context("Provider name cannot be represented in a model reference")?;
    ensure!(
        parsed_provider == Some(name),
        "Provider name cannot be round-tripped in a model reference"
    );

    let trimmed_url = base_url.trim();
    let parsed_url = reqwest::Url::parse(trimmed_url).context("Invalid base URL")?;
    ensure!(
        matches!(parsed_url.scheme(), "http" | "https"),
        "Base URL scheme must be http or https"
    );
    ensure!(parsed_url.host_str().is_some(), "Base URL must have a host");
    ensure!(
        parsed_url.username().is_empty() && parsed_url.password().is_none(),
        "Base URL must not contain userinfo/credentials"
    );
    ensure!(
        parsed_url.query().is_none(),
        "Base URL must not contain a query string"
    );
    ensure!(
        parsed_url.fragment().is_none(),
        "Base URL must not contain a fragment"
    );
    let clean_base_url = trimmed_url.trim_end_matches('/').to_string();

    let protocol = Protocol::parse(api).map_err(|_| {
        anyhow::anyhow!(
            "Unsupported API '{}'; setup supports openai-completions, openai-responses, and anthropic-messages",
            api
        )
    })?;

    let key = api_key.trim();
    let api_key = if key.is_empty() {
        None
    } else {
        ensure!(!key.starts_with('!'), "API key commands are not supported");
        if let Some(env_ref) = key.strip_prefix('$') {
            let var_name = env_ref
                .strip_prefix('{')
                .and_then(|s| s.strip_suffix('}'))
                .unwrap_or(env_ref);
            ensure!(
                !var_name.is_empty()
                    && var_name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                    && var_name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_'),
                "Invalid API key environment reference"
            );
        } else {
            ensure!(
                !key.chars().any(char::is_control),
                "API key must not contain control characters"
            );
        }
        Some(key.to_string())
    };

    let rig_provider = match protocol {
        Protocol::OpenAiCompletions | Protocol::OpenAiResponses => "openai",
        Protocol::AnthropicMessages => "anthropic",
    };
    Ok(Provider {
        rig_provider: Some(rig_provider.into()),
        api: protocol.as_str().to_string(),
        base_url: clean_base_url,
        api_key,
        models: Vec::new(),
    })
}

/// Resolve wizard input to the base Rig needs for both discovery and generation.
/// Accept a full models endpoint, but keep its suffix out of persisted settings.
/// Dialects whose paths already include `/v1` need that suffix removed as well;
/// OpenAI's paths do not, so its base must retain the version and proxy prefix.
fn normalized_base_url(provider: &Provider) -> Result<String> {
    let protocol = Protocol::parse(&provider.api)?;
    let dialect = provider.rig_provider.as_deref().unwrap_or(match protocol {
        Protocol::OpenAiCompletions | Protocol::OpenAiResponses => "openai",
        Protocol::AnthropicMessages => "anthropic",
    });
    let config = provider_registry::config(dialect, protocol, "")?;
    let mut url = reqwest::Url::parse(&provider.base_url).context("Invalid base URL")?;
    match config {
        ProviderConfig::OpenAi(cfg) => {
            let prefix = cfg
                .dialect
                .quirks
                .models_path
                .strip_suffix("/models")
                .context("Unsupported SDK model discovery path")?;
            let path = url.path().trim_end_matches('/');
            let path = path.strip_suffix("/models").unwrap_or(path);
            let path = if prefix.is_empty() {
                path
            } else {
                path.strip_suffix(prefix).unwrap_or(path)
            }
            .to_owned();
            url.set_path(&path);
            Ok(url.as_str().trim_end_matches('/').to_owned())
        }
        ProviderConfig::Anthropic(cfg) => {
            let path = url.path().trim_end_matches('/');
            let path = path.strip_suffix("/models").unwrap_or(path).to_owned();
            url.set_path(&path);
            Ok(cfg.with_base_url(url.as_str()).base_url)
        }
        _ => bail!("Unsupported provider configuration family"),
    }
}

enum DiscoveryAuth<'a> {
    OpenAi {
        auth: rig_core::providers::openai::wire::Auth,
        key: Option<&'a str>,
    },
    Anthropic {
        version: &'a str,
        key: Option<&'a str>,
    },
}

async fn fetch_discovery_json(
    client: &reqwest::Client,
    url: reqwest::Url,
    auth: DiscoveryAuth<'_>,
) -> Result<Value> {
    let mut request = client
        .get(url)
        .header(reqwest::header::ACCEPT, "application/json");

    request = match auth {
        DiscoveryAuth::OpenAi { auth, key } => {
            use rig_core::providers::openai::wire::Auth;
            if let Some(key) = key {
                match auth {
                    Auth::ApiKeyHeader => request.header("api-key", key),
                    Auth::Bearer | Auth::OptionalBearer => request.bearer_auth(key),
                }
            } else {
                request
            }
        }
        DiscoveryAuth::Anthropic { version, key } => {
            let req = request.header("anthropic-version", version);
            if let Some(key) = key {
                req.header("x-api-key", key)
            } else {
                req
            }
        }
    };

    let response = request
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("Failed to connect to model discovery endpoint"))?;

    let status = response.status();
    ensure!(
        status.is_success(),
        "Model discovery failed with HTTP status {}",
        status.as_u16()
    );

    ensure!(
        response
            .content_length()
            .is_none_or(|size| size <= DISCOVERY_BODY_LIMIT as u64),
        "Model discovery response exceeds body limit"
    );

    let mut bytes = Vec::new();
    let mut response = response;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| anyhow::anyhow!("Failed to read model discovery response body"))?
    {
        ensure!(
            chunk.len() <= DISCOVERY_BODY_LIMIT.saturating_sub(bytes.len()),
            "Model discovery response exceeds body limit"
        );
        bytes.extend_from_slice(&chunk);
    }

    serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("Invalid JSON response from model discovery endpoint"))
}

fn parse_discovered_models(
    value: &Value,
    total_items: &mut usize,
    seen: &mut HashSet<String>,
    models: &mut Vec<Model>,
) -> Result<()> {
    let items = if let Some(data) = value.get("data").and_then(Value::as_array) {
        data
    } else if let Some(arr) = value.as_array() {
        arr
    } else {
        bail!("Model discovery response missing 'data' array");
    };

    *total_items = total_items.saturating_add(items.len());
    ensure!(
        *total_items <= MAX_DISCOVERY_MODELS,
        "Too many discovered models (maximum 1024)"
    );

    for item in items {
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .context("Model discovery item missing 'id'")?;

        ensure!(
            !id.is_empty()
                && id.len() <= 4096
                && id == id.trim()
                && !id.chars().any(char::is_control)
                && !id.contains('<')
                && !id.contains('>'),
            "Invalid model ID in discovery response"
        );

        let name = item
            .get("name")
            .or_else(|| item.get("display_name"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|| id.to_string());

        let reasoning = item
            .get("reasoning")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let mut max_tokens = item
            .get("maxTokens")
            .or_else(|| item.get("max_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(4096);

        let context_window = item
            .get("contextWindow")
            .or_else(|| item.get("context_window"))
            .and_then(Value::as_u64)
            .unwrap_or(32768);

        // Do not invent a larger context window when an endpoint reports a
        // smaller limit than our default output budget.
        max_tokens = max_tokens.min(context_window);

        let input = if let Some(arr) = item.get("input").and_then(Value::as_array) {
            let list: Vec<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect();
            if list.iter().any(|s| s == "text") {
                list
            } else {
                vec!["text".into()]
            }
        } else {
            vec!["text".into()]
        };

        let model = Model {
            id: id.to_string(),
            name,
            reasoning,
            context_window,
            auto_compact_token_limit: None,
            effective_context_window_percent: 90,
            max_tokens,
            input,
            thinking_level_map: BTreeMap::new(),
            input_limits: None,
        };

        model
            .validate()
            .map_err(|_| anyhow::anyhow!("Discovered model failed validation"))?;

        if seen.insert(model.id.clone()) {
            models.push(model);
        }
    }

    Ok(())
}

/// Discovers available models from the provider endpoint.
///
/// Queries the SDK models path against the normalized base with a 30s deadline
/// and no redirects (following cursor pagination for Anthropic `/v1/models`).
/// Validates models against standard constraints, dedups by ID, and rejects empty responses.
/// Errors avoid reflecting server response bodies or credentials.
pub(super) async fn discover(provider: &Provider) -> Result<Vec<Model>> {
    let protocol = Protocol::parse(&provider.api)?;
    let dialect = provider.rig_provider.as_deref().unwrap_or(match protocol {
        Protocol::OpenAiCompletions | Protocol::OpenAiResponses => "openai",
        Protocol::AnthropicMessages => "anthropic",
    });

    let resolved_key = credential(provider.api_key.as_deref())?;
    let key_str = resolved_key.as_deref().unwrap_or("");
    let sdk_cfg = provider_registry::config(dialect, protocol, key_str)?;
    let base_url = normalized_base_url(provider)?;

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("Failed to build HTTP client")?;

    let mut models = Vec::new();
    let mut seen = HashSet::new();
    let mut total_items = 0usize;

    match sdk_cfg {
        ProviderConfig::OpenAi(cfg) => {
            let mut url =
                reqwest::Url::parse(&format!("{base_url}{}", cfg.dialect.quirks.models_path))
                    .context("Invalid discovery endpoint URL")?;
            if let Some(version) = &cfg.api_version {
                url.query_pairs_mut().append_pair("api-version", version);
            }
            let value = fetch_discovery_json(
                &client,
                url,
                DiscoveryAuth::OpenAi {
                    auth: cfg.auth,
                    key: resolved_key.as_deref(),
                },
            )
            .await?;
            parse_discovered_models(&value, &mut total_items, &mut seen, &mut models)?;
        }
        ProviderConfig::Anthropic(cfg) => {
            let mut after_id: Option<String> = None;
            for _ in 0..MAX_DISCOVERY_PAGES {
                let mut url = reqwest::Url::parse(&format!("{base_url}/v1/models"))
                    .context("Invalid discovery endpoint URL")?;
                if let Some(cursor) = &after_id {
                    url.query_pairs_mut().append_pair("after_id", cursor);
                }
                let value = fetch_discovery_json(
                    &client,
                    url,
                    DiscoveryAuth::Anthropic {
                        version: &cfg.version,
                        key: resolved_key.as_deref(),
                    },
                )
                .await?;
                let has_more = value.get("has_more").and_then(Value::as_bool) == Some(true);
                let next_cursor = value
                    .get("last_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                parse_discovered_models(&value, &mut total_items, &mut seen, &mut models)?;
                if !has_more {
                    break;
                }
                let Some(cursor) = next_cursor else {
                    break;
                };
                if after_id.as_deref() == Some(cursor.as_str()) {
                    break;
                }
                after_id = Some(cursor);
            }
        }
        _ => bail!("Unsupported provider configuration family"),
    }

    ensure!(!models.is_empty(), "No models discovered");
    Ok(models)
}

/// Prepares initial `Config` and `models.json` documents.
///
/// Stores all discovered models and the normalized base URL in the provider definition.
/// Restricts `enabledModels` to exact references of selected models.
/// Formats the first selected model as default with `/off` suffix.
pub(super) fn documents(
    name: &str,
    mut provider: Provider,
    enabled: &[bool],
) -> Result<(Config, Value)> {
    provider.base_url = normalized_base_url(&provider)?;
    ensure!(
        !name.is_empty()
            && name == name.trim()
            && !name.chars().any(|c| c.is_control() || c == '<' || c == '>'),
        "Invalid provider name"
    );
    ensure!(
        provider.models.len() <= 1024,
        "Too many models (maximum 1024)"
    );
    ensure!(
        enabled.len() == provider.models.len(),
        "Enabled flags count must match provider models count"
    );
    ensure!(
        enabled.iter().any(|&b| b),
        "At least one model must be enabled"
    );

    let mut enabled_models = Vec::new();
    let mut first_selected = None;

    for (model, &is_enabled) in provider.models.iter().zip(enabled) {
        if is_enabled {
            let model_ref = format_model_reference(name, &model.id, None);
            ensure!(model_ref.len() <= 4096, "Model reference is too long");
            ensure!(
                model_identity(&model_ref)? == (Some(name), model.id.as_str()),
                "Invalid discovered model reference"
            );
            enabled_models.push(model_ref);
            if first_selected.is_none() {
                first_selected = Some(model.id.as_str());
            }
        }
    }

    let default_id = first_selected.context("At least one model must be enabled")?;
    let default_model = format_model_reference(name, default_id, Some("off"));

    let config = Config {
        default_model,
        enabled_models,
        ..Config::default()
    };

    let provider_value = serde_json::to_value(&provider)?;
    let models_doc = json!({
        "providers": {
            name: provider_value
        }
    });

    Ok((config, models_doc))
}

/// Exclusive advisory lock over `.setup.lock`, held for one setup critical section.
///
/// The lock belongs to the open file description, so closing our descriptor only
/// unmakes it once every duplicate is gone -- including a duplicate inherited by
/// an unrelated, concurrently forked child that has not `exec`ed yet. Releasing
/// the lock explicitly in `Drop` ends the critical section deterministically
/// instead of letting it trail into another process's fork/exec window.
struct SetupLock(std::fs::File);

impl SetupLock {
    fn try_acquire(file: std::fs::File) -> Result<Self> {
        file.try_lock()
            .context("Another setup is saving configuration; retry shortly")?;
        Ok(Self(file))
    }
}

impl Drop for SetupLock {
    fn drop(&mut self) {
        // Only the lock owned by this description is released; a lock held by a
        // competing wizard's own description stays untouched.
        let _ = self.0.unlock();
    }
}

/// Prepares the sparrow configuration directory (0700) and acquires an exclusive OS lock (0600).
async fn prepare_setup_dir_and_lock(home: &Path) -> Result<(std::path::PathBuf, SetupLock)> {
    let directory = home.join(".config/sparrow");
    let mut builder = tokio::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(&directory).await?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).await?;
    }

    // An OS lock is released even after a crash. Serialize competing wizards
    // without publishing an empty models.json or leaving a stale lock directory.
    let mut lock_options = std::fs::OpenOptions::new();
    lock_options
        .create(true)
        .truncate(false)
        .read(true)
        .write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        lock_options.mode(0o600);
    }
    let lock = lock_options.open(directory.join(".setup.lock"))?;
    let lock = SetupLock::try_acquire(lock)?;

    Ok((directory, lock))
}

async fn check_models_not_exists(models_path: &Path) -> Result<()> {
    match tokio::fs::symlink_metadata(models_path).await {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
        Ok(_) => bail!("models.json already exists; refusing to overwrite"),
    }
}

fn write_models_noclobber(directory: &Path, models_path: &Path, models: &Value) -> Result<()> {
    let mut temp_models = tempfile::NamedTempFile::new_in(directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp_models
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    serde_json::to_writer_pretty(&mut temp_models, models)?;
    temp_models.as_file().sync_all()?;
    match temp_models.persist_noclobber(models_path) {
        Ok(_) => Ok(()),
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {
            bail!("models.json already exists; refusing to overwrite");
        }
        Err(e) => Err(e.error.into()),
    }
}

fn validate_manual_provider(name: &str, provider: &Provider) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name == name.trim()
            && !name.chars().any(|c| c.is_control() || c == '<' || c == '>'),
        "Invalid provider name: must be non-empty, trimmed, and without control characters or angle brackets"
    );
    let reference = format_model_reference(name, "test", None);
    let (parsed_provider, _) = model_identity(&reference)
        .context("Provider name cannot be represented in a model reference")?;
    ensure!(
        parsed_provider == Some(name),
        "Provider name cannot be round-tripped in a model reference"
    );

    crate::core::provider_registry::validate(provider.rig_provider.as_deref(), &provider.api)?;

    let parsed_url = reqwest::Url::parse(&provider.base_url).context("Invalid base URL")?;
    ensure!(
        matches!(parsed_url.scheme(), "http" | "https"),
        "Base URL scheme must be http or https"
    );
    ensure!(parsed_url.host_str().is_some(), "Base URL must have a host");
    ensure!(
        parsed_url.username().is_empty() && parsed_url.password().is_none(),
        "Base URL must not contain userinfo/credentials"
    );
    ensure!(
        parsed_url.query().is_none(),
        "Base URL must not contain a query string"
    );
    ensure!(
        parsed_url.fragment().is_none(),
        "Base URL must not contain a fragment"
    );

    if let Some(ref key) = provider.api_key {
        let key = key.trim();
        ensure!(!key.is_empty(), "API key cannot be empty if specified");
        ensure!(!key.starts_with('!'), "API key commands are not supported");
        if let Some(env_ref) = key.strip_prefix('$') {
            let var_name = env_ref
                .strip_prefix('{')
                .and_then(|s| s.strip_suffix('}'))
                .unwrap_or(env_ref);
            ensure!(
                !var_name.is_empty()
                    && var_name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                    && var_name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_'),
                "Invalid API key environment reference"
            );
        } else {
            ensure!(
                !key.chars().any(char::is_control),
                "API key must not contain control characters"
            );
        }
    }

    ensure!(
        provider.models.is_empty(),
        "Provider models must be empty for manual setup"
    );

    Ok(())
}

/// Persists a partial configuration marker for manual model definition.
///
/// Validates the provider, requires `provider.models` to be empty, and writes
/// only `models.json` containing `{"setupPendingProvider": name, "providers": {name: provider}}`.
/// Atomically persists without clobbering under the setup OS lock.
/// Does not create or rewrite `config.json`.
pub(super) async fn save_manual(home: &Path, name: &str, mut provider: Provider) -> Result<()> {
    validate_manual_provider(name, &provider)?;
    provider.base_url = normalized_base_url(&provider)?;

    let (directory, _lock) = prepare_setup_dir_and_lock(home).await?;
    let models_path = directory.join("models.json");
    check_models_not_exists(&models_path).await?;

    let provider_value = serde_json::to_value(&provider)?;
    let models_doc = json!({
        "setupPendingProvider": name,
        "providers": {
            name: provider_value
        }
    });

    write_models_noclobber(&directory, &models_path, &models_doc)?;
    Ok(())
}

/// Inspects `models.json` for a pending manual provider setup marker.
///
/// Returns:
/// - `Ok(None)` if `models.json` does not exist or has no marker.
/// - `Ok(Some(name))` if `setupPendingProvider` exists and the provider's `models` array is empty.
/// - `Ok(None)` when the user has edited `models.json` so that the provider's `models` array is non-empty.
/// - `Err(...)` if the marker is present but invalid, or if the referenced provider / models array is missing/malformed.
pub(super) async fn pending_manual(home: &Path) -> Result<Option<String>> {
    let models_path = home.join(".config/sparrow/models.json");
    let bytes = match tokio::fs::read(&models_path).await {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };

    let val: Value = serde_json::from_slice(&bytes)
        .map_err(|e| anyhow::anyhow!("Invalid JSON in {}: {e}", models_path.display()))?;

    ensure!(
        val.is_object(),
        "{} must be a JSON object",
        models_path.display()
    );

    let Some(marker_val) = val.get("setupPendingProvider") else {
        return Ok(None);
    };

    let marker = marker_val
        .as_str()
        .context("Invalid setupPendingProvider marker: must be a non-empty string provider name")?;
    ensure!(
        !marker.is_empty() && marker == marker.trim(),
        "Invalid setupPendingProvider marker: provider name must not be empty or untrimmed"
    );

    let providers = val
        .get("providers")
        .and_then(Value::as_object)
        .context("Missing or invalid 'providers' object in models.json with pending setup")?;

    let provider = providers.get(marker).and_then(Value::as_object).with_context(|| {
        format!("Pending provider '{marker}' referenced in setupPendingProvider is missing in models.json")
    })?;

    let models = provider
        .get("models")
        .and_then(Value::as_array)
        .with_context(|| {
            format!("Provider '{marker}' in models.json is missing a valid 'models' array")
        })?;

    if models.is_empty() {
        Ok(Some(marker.to_string()))
    } else {
        // User has added models; manual completion has been filled.
        Ok(None)
    }
}

/// Atomically persists configuration and models.
///
/// Validates models using `catalog_models`.
/// Preserves global settings in any existing `config.json` while overriding
/// `defaultModel` and `enabledModels`.
/// Persists private files (0600) in directory (0700).
/// Never overwrites existing `models.json`.
/// Commits `models.json` LAST so that cancellation or crash beforehand causes
/// the wizard to rerun on the next launch.
pub(super) async fn save(home: &Path, config: &Config, models: &Value) -> Result<()> {
    let catalog = catalog_models(models).context("Failed to validate models catalog")?;
    catalog
        .default_selection(config)
        .context("Configured default model is invalid in the model catalog")?;

    let (directory, _lock) = prepare_setup_dir_and_lock(home).await?;
    let models_path = directory.join("models.json");
    check_models_not_exists(&models_path).await?;

    let config_path = directory.join("config.json");
    let config_value = if tokio::fs::try_exists(&config_path).await? {
        let bytes = tokio::fs::read(&config_path).await?;
        let mut val: Value =
            serde_json::from_slice(&bytes).context("Invalid JSON in existing config.json")?;
        ensure!(
            val.is_object(),
            "Existing config.json must be a JSON object"
        );
        let obj = val.as_object_mut().unwrap();
        obj.insert("defaultModel".into(), json!(&config.default_model));
        obj.insert("enabledModels".into(), json!(&config.enabled_models));
        val
    } else {
        serde_json::to_value(config)?
    };

    let mut temp_config = tempfile::NamedTempFile::new_in(&directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp_config
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    serde_json::to_writer_pretty(&mut temp_config, &config_value)?;
    temp_config.as_file().sync_all()?;
    temp_config.persist(&config_path).map_err(|e| e.error)?;

    write_models_noclobber(&directory, &models_path, models)?;

    Ok(())
}

#[cfg(test)]
mod tests;
