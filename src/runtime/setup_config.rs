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

use crate::core::config::{
    Config, Model, Provider, catalog_models, credential, format_model_reference, model_identity,
};

const DISCOVERY_BODY_LIMIT: usize = 4 * 1024 * 1024;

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
/// Supported APIs: `openai-completions` and `openai-responses`.
/// Dialect is pinned to `Some("openai")`.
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

    ensure!(
        api == "openai-completions" || api == "openai-responses",
        "Unsupported API '{}'; setup supports openai-completions and openai-responses",
        api
    );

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

    Ok(Provider {
        rig_provider: Some("openai".into()),
        api: api.to_string(),
        base_url: clean_base_url,
        api_key,
        auth_path: None,
        models: Vec::new(),
    })
}

/// Resolve wizard input to the base Rig needs for both discovery and generation.
/// Accept a full models endpoint, but keep its suffix out of persisted settings.
/// Dialects whose paths already include `/v1` need that suffix removed as well;
/// OpenAI's paths do not, so its base must retain the version and proxy prefix.
fn normalized_base_url(provider: &Provider) -> Result<String> {
    let config = crate::core::provider_registry::config(
        provider.rig_provider.as_deref().unwrap_or("openai"),
        "",
    )?;
    let prefix = config
        .dialect
        .quirks
        .models_path
        .strip_suffix("/models")
        .context("Unsupported SDK model discovery path")?;
    let mut url = reqwest::Url::parse(&provider.base_url).context("Invalid base URL")?;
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

/// Discovers available models from the provider endpoint.
///
/// Queries the SDK models path against the normalized base with a 30s deadline
/// and no redirects.
/// Validates models against standard constraints, dedups by ID, and rejects empty responses.
/// Errors avoid reflecting server response bodies or credentials.
pub(super) async fn discover(provider: &Provider) -> Result<Vec<Model>> {
    let dialect = provider.rig_provider.as_deref().unwrap_or("openai");

    if dialect == "chatgpt" || provider.api == "openai-codex-responses" {
        bail!("ChatGPT subscription has no model discovery endpoint; configure models manually");
    }

    let resolved_key = credential(provider.api_key.as_deref())?;
    let key_str = resolved_key.as_deref().unwrap_or("");
    let sdk_cfg = crate::core::provider_registry::config(dialect, key_str)?;
    let base_url = normalized_base_url(provider)?;
    let mut url = reqwest::Url::parse(&format!("{base_url}{}", sdk_cfg.dialect.quirks.models_path))
        .context("Invalid discovery endpoint URL")?;
    if let Some(version) = &sdk_cfg.api_version {
        url.query_pairs_mut().append_pair("api-version", version);
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("Failed to build HTTP client")?;

    let mut request = client
        .get(url)
        .header(reqwest::header::ACCEPT, "application/json");

    if let Some(key) = &resolved_key {
        use rig_core::providers::openai::wire::Auth;
        request = match sdk_cfg.auth {
            Auth::ApiKeyHeader => request.header("api-key", key),
            Auth::Bearer | Auth::OptionalBearer => request.bearer_auth(key),
        };
    }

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

    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("Invalid JSON response from model discovery endpoint"))?;

    let items = if let Some(data) = value.get("data").and_then(Value::as_array) {
        data
    } else if let Some(arr) = value.as_array() {
        arr
    } else {
        bail!("Model discovery response missing 'data' array");
    };

    ensure!(
        items.len() <= 1024,
        "Too many discovered models (maximum 1024)"
    );
    let mut models = Vec::new();
    let mut seen = HashSet::new();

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
        provider
            .auth_path
            .as_ref()
            .is_none_or(|path| path.is_absolute()),
        "oauthCachePath must be absolute"
    );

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
    let catalog = catalog_models(home, models).context("Failed to validate models catalog")?;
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
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    #[tokio::test]
    async fn needed_identifies_missing_and_existing_configurations() {
        let home = tempfile::tempdir().unwrap();

        // 1. Fresh directory: models.json missing -> needed
        assert!(needed(home.path()).await.unwrap());

        // 2. config.json present, but models.json missing -> needed
        let sparrow_dir = home.path().join(".config/sparrow");
        tokio::fs::create_dir_all(&sparrow_dir).await.unwrap();
        tokio::fs::write(
            sparrow_dir.join("config.json"),
            br#"{"defaultModel":"deepseek/flash/off"}"#,
        )
        .await
        .unwrap();
        assert!(needed(home.path()).await.unwrap());

        // 3. models.json present, config.json removed -> NOT needed
        tokio::fs::remove_file(sparrow_dir.join("config.json"))
            .await
            .unwrap();
        tokio::fs::write(
            sparrow_dir.join("models.json"),
            br#"{"providers":{"test":{"api":"openai-completions","baseUrl":"http://localhost","models":[]}}}"#,
        )
        .await
        .unwrap();
        assert!(!needed(home.path()).await.unwrap());

        // 4. Both present -> NOT needed
        tokio::fs::write(
            sparrow_dir.join("config.json"),
            br#"{"defaultModel":"test/m1/off"}"#,
        )
        .await
        .unwrap();
        assert!(!needed(home.path()).await.unwrap());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dangling_models_symlink_is_existing_configuration() {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().join(".config/sparrow");
        std::fs::create_dir_all(&directory).unwrap();
        std::os::unix::fs::symlink("missing-models.json", directory.join("models.json")).unwrap();
        assert!(!needed(home.path()).await.unwrap());
    }

    #[test]
    fn provider_construction_and_validation() {
        // Valid provider
        let p = provider(
            "openai",
            "https://api.openai.com/v1",
            "openai-completions",
            "sk-secret",
        )
        .unwrap();
        assert_eq!(p.rig_provider.as_deref(), Some("openai"));
        assert_eq!(p.api, "openai-completions");
        assert_eq!(p.base_url, "https://api.openai.com/v1");
        assert_eq!(p.api_key.as_deref(), Some("sk-secret"));

        // openai-responses supported
        let p = provider("resp", "http://127.0.0.1:8000/", "openai-responses", "").unwrap();
        assert_eq!(p.api, "openai-responses");
        assert_eq!(p.base_url, "http://127.0.0.1:8000"); // Trailing slash stripped
        assert_eq!(p.api_key, None); // Blank key normalized to None

        // Environment variable API keys
        let p = provider(
            "p",
            "http://localhost",
            "openai-completions",
            "$OPENAI_API_KEY",
        )
        .unwrap();
        assert_eq!(p.api_key.as_deref(), Some("$OPENAI_API_KEY"));
        let p = provider("p", "http://localhost", "openai-completions", "${MY_KEY_2}").unwrap();
        assert_eq!(p.api_key.as_deref(), Some("${MY_KEY_2}"));

        // Provider name with slash representable in < >
        let p = provider("my/provider", "http://localhost", "openai-completions", "").unwrap();
        assert_eq!(p.rig_provider.as_deref(), Some("openai"));

        // Invalid API key references
        assert!(provider("p", "http://localhost", "openai-completions", "!cmd").is_err());
        assert!(provider("p", "http://localhost", "openai-completions", "$1INVALID").is_err());
        assert!(
            provider(
                "p",
                "http://localhost",
                "openai-completions",
                "$INVALID-CHAR"
            )
            .is_err()
        );
        assert!(provider("p", "http://localhost", "openai-completions", "${UNCLOSED").is_err());

        // Invalid provider names
        assert!(provider("", "http://localhost", "openai-completions", "").is_err());
        assert!(provider("   ", "http://localhost", "openai-completions", "").is_err());
        assert!(provider(" name", "http://localhost", "openai-completions", "").is_err());
        assert!(provider("<provider>", "http://localhost", "openai-completions", "").is_err());
        assert!(provider("prov\x00name", "http://localhost", "openai-completions", "").is_err());

        // Invalid URLs
        assert!(provider("p", "ftp://example.com", "openai-completions", "").is_err());
        assert!(
            provider(
                "p",
                "http://user:pass@example.com",
                "openai-completions",
                ""
            )
            .is_err()
        );
        assert!(provider("p", "http://example.com?q=1", "openai-completions", "").is_err());
        assert!(provider("p", "http://example.com#fragment", "openai-completions", "").is_err());
        assert!(provider("p", "not-a-url", "openai-completions", "").is_err());

        // Unsupported APIs
        assert!(provider("p", "http://localhost", "openai-codex-responses", "").is_err());
        assert!(provider("p", "http://localhost", "anthropic-messages", "").is_err());
    }

    #[tokio::test]
    async fn discover_models_mock_flow_and_defaults() {
        let auth_received = Arc::new(Mutex::new(None));
        let path_received = Arc::new(Mutex::new(None));
        let auth_clone = auth_received.clone();
        let path_clone = path_received.clone();

        let app = axum::Router::new().route(
            "/custom/models",
            axum::routing::get(move |headers: axum::http::HeaderMap| {
                let auth_clone = auth_clone.clone();
                let path_clone = path_clone.clone();
                async move {
                    *auth_clone.lock().await = headers
                        .get(axum::http::header::AUTHORIZATION)
                        .and_then(|h| h.to_str().ok())
                        .map(String::from);
                    *path_clone.lock().await = Some("/custom/models".to_string());

                    axum::Json(json!({
                        "object": "list",
                        "data": [
                            {"id": "gpt-4o"},
                            {
                                "id": "reasoning-model",
                                "name": "Custom Reasoning",
                                "contextWindow": 128000,
                                "maxTokens": 16384,
                                "reasoning": true,
                                "input": ["text", "image"]
                            },
                            {"id": "gpt-4o"} // Duplicate, should be deduplicated
                        ]
                    }))
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let base_url = format!("http://{addr}/custom");
        let prov = provider("test-prov", &base_url, "openai-completions", "test-secret").unwrap();

        let models = discover(&prov).await.unwrap();
        server.abort();
        let _ = server.await;

        assert_eq!(
            *auth_received.lock().await,
            Some("Bearer test-secret".to_string())
        );
        assert_eq!(
            *path_received.lock().await,
            Some("/custom/models".to_string())
        );

        // Deduplication verified (3 returned, 2 unique)
        assert_eq!(models.len(), 2);

        // Conservative defaults for gpt-4o
        let m0 = &models[0];
        assert_eq!(m0.id, "gpt-4o");
        assert_eq!(m0.name, "gpt-4o");
        assert_eq!(m0.context_window, 32768);
        assert_eq!(m0.max_tokens, 4096);
        assert!(!m0.reasoning);
        assert_eq!(m0.input, vec!["text".to_string()]);

        // Metadata respected for reasoning-model
        let m1 = &models[1];
        assert_eq!(m1.id, "reasoning-model");
        assert_eq!(m1.name, "Custom Reasoning");
        assert_eq!(m1.context_window, 128000);
        assert_eq!(m1.max_tokens, 16384);
        assert!(m1.reasoning);
        assert_eq!(m1.input, vec!["text".to_string(), "image".to_string()]);
    }

    #[tokio::test]
    async fn discover_error_handling_and_security() {
        let app = axum::Router::new()
            .route(
                "/error/models",
                axum::routing::get(|| async {
                    (
                        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                        "sensitive_stack_trace_token_12345",
                    )
                }),
            )
            .route(
                "/redirect/models",
                axum::routing::get(|| async {
                    (
                        axum::http::StatusCode::FOUND,
                        [(
                            axum::http::header::LOCATION,
                            "http://127.0.0.1/other/models",
                        )],
                        "Redirecting",
                    )
                }),
            )
            .route(
                "/empty/models",
                axum::routing::get(|| async { axum::Json(json!({"data": []})) }),
            )
            .route(
                "/too-many/models",
                axum::routing::get(|| async {
                    axum::Json(json!({"data": vec![json!({"id": "model"}); 1025]}))
                }),
            )
            .route(
                "/oversized/models",
                axum::routing::get(|| async { "x".repeat(DISCOVERY_BODY_LIMIT + 1) }),
            )
            .route(
                "/invalid-id/models",
                axum::routing::get(|| async {
                    axum::Json(json!({"data": [{"id": "<bracketed>"}]}))
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        // 1. Error status does not reflect body
        let prov = provider(
            "p",
            &format!("http://{addr}/error"),
            "openai-completions",
            "sec",
        )
        .unwrap();
        let err = discover(&prov).await.unwrap_err();
        assert!(err.to_string().contains("500"));
        assert!(
            !err.to_string()
                .contains("sensitive_stack_trace_token_12345")
        );

        // 2. Redirects rejected (protects credentials)
        let prov = provider(
            "p",
            &format!("http://{addr}/redirect"),
            "openai-completions",
            "sec",
        )
        .unwrap();
        let err = discover(&prov).await.unwrap_err();
        assert!(err.to_string().contains("302"));

        // 3. Empty data array rejected
        let prov = provider(
            "p",
            &format!("http://{addr}/empty"),
            "openai-completions",
            "",
        )
        .unwrap();
        assert!(discover(&prov).await.is_err());

        // 4. Invalid model ID rejected
        let prov = provider(
            "p",
            &format!("http://{addr}/invalid-id"),
            "openai-completions",
            "",
        )
        .unwrap();
        assert!(discover(&prov).await.is_err());

        for path in ["too-many", "oversized"] {
            let prov = provider(
                "p",
                &format!("http://{addr}/{path}"),
                "openai-completions",
                "",
            )
            .unwrap();
            assert!(
                discover(&prov).await.is_err(),
                "unbounded response accepted: {path}"
            );
        }

        server.abort();
        let _ = server.await;
    }

    #[test]
    fn documents_exact_selection_references_and_defaults() {
        let prov = provider(
            "my/provider",
            "http://localhost:8080/v1",
            "openai-completions",
            "key",
        )
        .unwrap();

        let mut prov = prov;
        prov.models = vec![
            Model {
                id: "plain-model".into(),
                name: "Plain Model".into(),
                reasoning: false,
                context_window: 32768,
                auto_compact_token_limit: None,
                effective_context_window_percent: 90,
                max_tokens: 4096,
                input: vec!["text".into()],
                thinking_level_map: BTreeMap::new(),
                input_limits: None,
            },
            Model {
                id: "org/namespaced-model".into(),
                name: "Namespaced".into(),
                reasoning: true,
                context_window: 65536,
                auto_compact_token_limit: None,
                effective_context_window_percent: 90,
                max_tokens: 8192,
                input: vec!["text".into()],
                thinking_level_map: BTreeMap::new(),
                input_limits: None,
            },
        ];

        // Mismatched enabled count fails
        assert!(documents("my/provider", prov.clone(), &[true]).is_err());
        // No enabled models fails
        assert!(documents("my/provider", prov.clone(), &[false, false]).is_err());

        // Select only the second model
        let (config, models_doc) = documents("my/provider", prov.clone(), &[false, true]).unwrap();
        assert_eq!(
            config.default_model,
            "<my/provider>/<org/namespaced-model>/off"
        );
        assert_eq!(
            config.enabled_models,
            vec!["<my/provider>/<org/namespaced-model>"]
        );
        // All models stored in provider document
        assert_eq!(
            models_doc["providers"]["my/provider"]["models"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        // Select both models: first selected is default
        let (config, _) = documents("my/provider", prov, &[true, true]).unwrap();
        assert_eq!(config.default_model, "<my/provider>/plain-model/off");
        assert_eq!(
            config.enabled_models,
            vec![
                "<my/provider>/plain-model",
                "<my/provider>/<org/namespaced-model>"
            ]
        );
    }

    #[tokio::test]
    async fn save_atomic_persistence_permissions_and_no_clobber() {
        let home = tempfile::tempdir().unwrap();

        let mut prov = provider(
            "custom-prov",
            "http://127.0.0.1:8080",
            "openai-completions",
            "test-key",
        )
        .unwrap();
        prov.models = vec![Model {
            id: "test-model".into(),
            name: "Test Model".into(),
            reasoning: false,
            context_window: 32768,
            auto_compact_token_limit: None,
            effective_context_window_percent: 90,
            max_tokens: 4096,
            input: vec!["text".into()],
            thinking_level_map: BTreeMap::new(),
            input_limits: None,
        }];

        let (config, models_doc) = documents("custom-prov", prov, &[true]).unwrap();

        // Pre-create config.json with custom settings to test preservation
        let dir = home.path().join(".config/sparrow");
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let pre_config = json!({
            "agent": {"requestTimeoutMs": 77777},
            "customPreservedSetting": "preserved-value"
        });
        tokio::fs::write(
            dir.join("config.json"),
            serde_json::to_vec(&pre_config).unwrap(),
        )
        .await
        .unwrap();

        // models.json does not exist yet -> needed is true
        assert!(needed(home.path()).await.unwrap());

        // Another wizard's OS lock prevents any changes to the user's config.
        let lock = SetupLock::try_acquire(
            std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(dir.join(".setup.lock"))
                .unwrap(),
        )
        .unwrap();
        assert!(save(home.path(), &config, &models_doc).await.is_err());
        assert_eq!(
            serde_json::from_slice::<Value>(
                &tokio::fs::read(dir.join("config.json")).await.unwrap()
            )
            .unwrap(),
            pre_config
        );
        assert!(!dir.join("models.json").exists());
        drop(lock);

        // Perform save
        save(home.path(), &config, &models_doc).await.unwrap();

        // models.json now exists -> needed is false
        assert!(!needed(home.path()).await.unwrap());

        // Verify file modes on Unix
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode();
            assert_eq!(dir_mode & 0o777, 0o700);

            let cfg_mode = std::fs::metadata(dir.join("config.json"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(cfg_mode & 0o777, 0o600);

            let models_mode = std::fs::metadata(dir.join("models.json"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(models_mode & 0o777, 0o600);
        }

        // Verify preserved fields in config.json
        let saved_config: Value =
            serde_json::from_slice(&tokio::fs::read(dir.join("config.json")).await.unwrap())
                .unwrap();
        assert_eq!(saved_config["agent"]["requestTimeoutMs"], 77777);
        assert_eq!(saved_config["customPreservedSetting"], "preserved-value");
        assert_eq!(saved_config["defaultModel"], "custom-prov/test-model/off");
        assert_eq!(
            saved_config["enabledModels"],
            json!(["custom-prov/test-model"])
        );

        // No-clobber must also leave the existing global config untouched.
        let config_before = tokio::fs::read(dir.join("config.json")).await.unwrap();
        let models_before = tokio::fs::read(dir.join("models.json")).await.unwrap();
        let different_config = Config {
            default_model: "custom-prov/test-model/off".into(),
            enabled_models: vec![],
            ..config.clone()
        };
        assert!(
            save(home.path(), &different_config, &models_doc)
                .await
                .is_err()
        );
        assert_eq!(
            tokio::fs::read(dir.join("config.json")).await.unwrap(),
            config_before
        );
        assert_eq!(
            tokio::fs::read(dir.join("models.json")).await.unwrap(),
            models_before
        );

        // Full round-trip verification with core config loader
        let (loaded_cfg, loaded_models) = crate::core::config::load(home.path()).await.unwrap();
        assert_eq!(loaded_cfg.default_model, "custom-prov/test-model/off");
        let selection = loaded_models.default_selection(&loaded_cfg).unwrap();
        assert_eq!(selection.provider, "custom-prov");
        assert_eq!(selection.model.id, "test-model");
        assert_eq!(selection.thinking, "off");
    }

    #[tokio::test]
    async fn save_manual_persisting_marker_and_preserving_config() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".config/sparrow");
        tokio::fs::create_dir_all(&dir).await.unwrap();

        let pre_config = json!({
            "agent": {"requestTimeoutMs": 88888},
            "customGlobal": "keep-me"
        });
        let config_bytes = serde_json::to_vec_pretty(&pre_config).unwrap();
        tokio::fs::write(dir.join("config.json"), &config_bytes)
            .await
            .unwrap();

        let prov = provider(
            "manual-prov",
            "http://127.0.0.1:8000/models",
            "openai-completions",
            "test-key",
        )
        .unwrap();

        // 1. save_manual with non-empty models fails
        let mut invalid_prov = prov.clone();
        invalid_prov.models = vec![Model {
            id: "m".into(),
            name: "m".into(),
            reasoning: false,
            context_window: 32768,
            auto_compact_token_limit: None,
            effective_context_window_percent: 90,
            max_tokens: 4096,
            input: vec!["text".into()],
            thinking_level_map: BTreeMap::new(),
            input_limits: None,
        }];
        assert!(
            save_manual(home.path(), "manual-prov", invalid_prov)
                .await
                .is_err()
        );

        // 2. save_manual succeeds with empty models
        save_manual(home.path(), "manual-prov", prov.clone())
            .await
            .unwrap();

        // config.json was not created or modified
        let current_config = tokio::fs::read(dir.join("config.json")).await.unwrap();
        assert_eq!(current_config, config_bytes);

        // models.json has setupPendingProvider marker
        let models_content: Value =
            serde_json::from_slice(&tokio::fs::read(dir.join("models.json")).await.unwrap())
                .unwrap();
        assert_eq!(models_content["setupPendingProvider"], "manual-prov");
        assert_eq!(
            models_content["providers"]["manual-prov"]["baseUrl"],
            "http://127.0.0.1:8000"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let models_mode = std::fs::metadata(dir.join("models.json"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(models_mode & 0o777, 0o600);
        }

        // 3. No-clobber prevents overwrite
        assert!(save_manual(home.path(), "manual-prov", prov).await.is_err());
    }

    #[tokio::test]
    async fn pending_manual_states_and_validation() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".config/sparrow");

        // 1. Missing models.json -> None
        assert_eq!(pending_manual(home.path()).await.unwrap(), None);

        // 2. Plain models.json without marker -> None
        tokio::fs::create_dir_all(&dir).await.unwrap();
        tokio::fs::write(
            dir.join("models.json"),
            br#"{"providers":{"p":{"api":"openai-completions","baseUrl":"http://localhost","models":[]}}}"#,
        )
        .await
        .unwrap();
        assert_eq!(pending_manual(home.path()).await.unwrap(), None);

        // 3. Marker exists and models array is empty -> Some(marker)
        tokio::fs::write(
            dir.join("models.json"),
            br#"{"setupPendingProvider":"my-p","providers":{"my-p":{"api":"openai-completions","baseUrl":"http://localhost","models":[]}}}"#,
        )
        .await
        .unwrap();
        assert_eq!(
            pending_manual(home.path()).await.unwrap(),
            Some("my-p".to_string())
        );

        // 4. User edits models.json and adds a model -> None (marker can stay)
        tokio::fs::write(
            dir.join("models.json"),
            br#"{"setupPendingProvider":"my-p","providers":{"my-p":{"api":"openai-completions","baseUrl":"http://localhost","models":[{"id":"m1","name":"m1","reasoning":false,"contextWindow":4096,"maxTokens":1024}]}}}"#,
        )
        .await
        .unwrap();
        assert_eq!(pending_manual(home.path()).await.unwrap(), None);

        // 5. Marker invalid / missing provider / malformed -> explicit error
        // Marker missing from providers:
        tokio::fs::write(
            dir.join("models.json"),
            br#"{"setupPendingProvider":"missing-p","providers":{}}"#,
        )
        .await
        .unwrap();
        assert!(pending_manual(home.path()).await.is_err());

        // Models array missing:
        tokio::fs::write(
            dir.join("models.json"),
            br#"{"setupPendingProvider":"my-p","providers":{"my-p":{"api":"openai-completions","baseUrl":"http://localhost"}}}"#,
        )
        .await
        .unwrap();
        assert!(pending_manual(home.path()).await.is_err());

        // Marker is not a nonempty string, including null:
        for marker in [json!(123), Value::Null, json!(""), json!(" p ")] {
            tokio::fs::write(
                dir.join("models.json"),
                serde_json::to_vec(&json!({
                    "setupPendingProvider": marker, "providers": {}
                }))
                .unwrap(),
            )
            .await
            .unwrap();
            assert!(pending_manual(home.path()).await.is_err());
        }
    }

    #[test]
    fn normalized_bases_preserve_proxy_prefixes_and_follow_sdk_paths() {
        for (dialect, path, expected) in [
            ("openai", "", ""),
            ("openai", "/models/", ""),
            ("openai", "/proxy/v1/models", "/proxy/v1"),
            ("openai", "/proxy/v1/", "/proxy/v1"),
            ("together", "/proxy", "/proxy"),
            ("together", "/proxy/v1/", "/proxy"),
            ("together", "/proxy/models", "/proxy"),
            ("together", "/proxy/v1/models/", "/proxy"),
            ("together", "/proxy/v10", "/proxy/v10"),
            ("together", "/proxy%20prefix/v1/models", "/proxy%20prefix"),
        ] {
            let mut provider = provider(
                "test",
                &format!("https://example.com{path}"),
                "openai-completions",
                "",
            )
            .unwrap();
            provider.rig_provider = Some(dialect.into());
            assert_eq!(
                normalized_base_url(&provider).unwrap(),
                format!("https://example.com{expected}"),
                "{dialect}: {path}"
            );
        }
    }

    #[tokio::test]
    async fn discovery_saved_base_url_matches_completion_requests() {
        use rig_core::{
            completion::CompletionRequest,
            providers::openai::{Route, wire::OpenAiWire},
            wire::{Mode, Wire},
        };

        let app = axum::Router::new().route(
            "/proxy/v1/models",
            axum::routing::get(|headers: axum::http::HeaderMap| async move {
                assert_eq!(headers["authorization"], "Bearer together-key");
                axum::Json(json!({"data": [{"id": "model"}]}))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        for (dialect, api, prefix, saved_prefix, completion_path) in [
            (
                "together/openai",
                "openai-completions",
                "proxy",
                "proxy",
                "/proxy/v1/chat/completions",
            ),
            (
                "together/openai",
                "openai-completions",
                "proxy/v1",
                "proxy",
                "/proxy/v1/chat/completions",
            ),
            (
                "together/openai",
                "openai-completions",
                "proxy/v1/models/",
                "proxy",
                "/proxy/v1/chat/completions",
            ),
            (
                "openai",
                "openai-completions",
                "proxy/v1/models",
                "proxy/v1",
                "/proxy/v1/chat/completions",
            ),
            (
                "openai",
                "openai-responses",
                "proxy/v1/models/",
                "proxy/v1",
                "/proxy/v1/responses",
            ),
            (
                "xai",
                "openai-responses",
                "proxy/v1/models",
                "proxy",
                "/proxy/v1/responses",
            ),
        ] {
            let home = tempfile::tempdir().unwrap();
            let mut provider = provider(
                "test",
                &format!("http://{addr}/{prefix}"),
                api,
                "together-key",
            )
            .unwrap();
            provider.rig_provider = Some(dialect.into());
            provider.models = discover(&provider).await.unwrap();
            assert_eq!(provider.models[0].id, "model");

            let (config, document) = documents("test", provider, &[true]).unwrap();
            save(home.path(), &config, &document).await.unwrap();
            let (config, models) = crate::core::config::load(home.path()).await.unwrap();
            let selection = models.default_selection(&config).unwrap();
            let provider = &models.providers[&selection.provider];
            assert_eq!(
                provider.base_url,
                format!("http://{addr}/{saved_prefix}"),
                "{dialect}: {prefix}"
            );

            // Use the reloaded base and the same Rig routing as the runtime.
            let route = if api == "openai-completions" {
                Route::Chat
            } else {
                Route::Responses
            };
            let config = crate::core::provider_registry::config(dialect, "together-key")
                .unwrap()
                .with_base_url(&provider.base_url)
                .with_route(route);
            let encoded = OpenAiWire::new(config, &selection.model.id)
                .encode(CompletionRequest::new("hello"), Mode::Streaming)
                .unwrap();
            assert_eq!(encoded.request.uri().path(), completion_path);
        }
        server.abort();
        let _ = server.await;
    }

    #[tokio::test]
    async fn discover_quirks_azure_and_chatgpt() {
        let auth_received = Arc::new(Mutex::new(None));
        let path_received = Arc::new(Mutex::new(None));
        let auth_clone = auth_received.clone();
        let path_clone = path_received.clone();

        let app = axum::Router::new().route(
            "/openai/models",
            axum::routing::get(
                move |headers: axum::http::HeaderMap, uri: axum::http::Uri| {
                    let auth_clone = auth_clone.clone();
                    let path_clone = path_clone.clone();
                    async move {
                        *auth_clone.lock().await = headers
                            .get("api-key")
                            .and_then(|h| h.to_str().ok())
                            .map(String::from);
                        *path_clone.lock().await = Some(uri.to_string());

                        axum::Json(json!({
                            "data": [{"id": "azure-gpt-4o"}]
                        }))
                    }
                },
            ),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        // Azure provider uses api-key header and preserves base_url prefix
        let mut azure_prov = provider(
            "azure-test",
            &format!("http://{addr}/openai"),
            "openai-completions",
            "azure-secret",
        )
        .unwrap();
        azure_prov.rig_provider = Some("azure".into());

        let models = discover(&azure_prov).await.unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "azure-gpt-4o");
        assert_eq!(
            *auth_received.lock().await,
            Some("azure-secret".to_string())
        );
        assert!(
            path_received
                .lock()
                .await
                .as_ref()
                .unwrap()
                .contains("api-version=")
        );

        // Provider URL already ending with /models does not append path twice
        let prov_trailing = provider(
            "trail",
            &format!("http://{addr}/openai/models"),
            "openai-completions",
            "azure-secret",
        )
        .unwrap();
        let mut prov_trailing = prov_trailing;
        prov_trailing.rig_provider = Some("azure".into());
        let models_trailing = discover(&prov_trailing).await.unwrap();
        assert_eq!(models_trailing.len(), 1);

        // ChatGPT subscription has no discovery: explicit error
        let mut chatgpt_prov = provider(
            "chatgpt",
            "https://chatgpt.com/backend-api/codex",
            "openai-completions",
            "",
        )
        .unwrap();
        chatgpt_prov.rig_provider = Some("chatgpt".into());
        let err = discover(&chatgpt_prov).await.unwrap_err();
        assert!(err.to_string().contains("ChatGPT subscription"));

        server.abort();
        let _ = server.await;
    }

    /// Duplicates the setup lock's descriptor, like a child forked by a concurrent
    /// test that has not `exec`ed yet: both copies share one open file description,
    /// so closing just one of them cannot end the critical section.
    #[cfg(unix)]
    fn duplicate_setup_lock(lock: &SetupLock) -> std::fs::File {
        lock.0.try_clone().unwrap()
    }

    /// Opens `.setup.lock` without taking the lock, to probe the file directly.
    #[cfg(unix)]
    fn open_setup_lock(dir: &Path) -> std::fs::File {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(dir.join(".setup.lock"))
            .unwrap()
    }

    // Regression: the lock used to be released only by `close()`. A descriptor
    // duplicate inherited by a concurrent test's fork/exec window kept the open
    // file description (and therefore the flock) alive, so the next `save()` failed
    // with EWOULDBLOCK even after the guard was dropped -- the intermittent failure
    // of `save_atomic_persistence_permissions_and_no_clobber`. `Drop` now unlocks
    // explicitly, which releases the whole description regardless of duplicates.
    // Unix-only: the `flock` open-file-description semantics this asserts do not
    // hold on Windows handle-based locking.
    #[cfg(unix)]
    #[tokio::test]
    async fn setup_lock_release_is_explicit_even_when_the_descriptor_was_duplicated() {
        let home = tempfile::tempdir().unwrap();
        let (directory, lock) = prepare_setup_dir_and_lock(home.path()).await.unwrap();
        let inherited = duplicate_setup_lock(&lock);

        // Held: competing wizards are still rejected.
        assert!(prepare_setup_dir_and_lock(home.path()).await.is_err());

        drop(lock);
        // `inherited` still pins the same open file description, so only the
        // explicit unlock in `Drop` can have released the lock at this point.
        if let Err(error) = prepare_setup_dir_and_lock(home.path()).await {
            panic!("setup lock stayed held after the guard was dropped: {error:#}");
        }
        drop(inherited);
        assert!(directory.join(".setup.lock").exists());
    }

    #[cfg(unix)]
    const HOLDER_ROLE: &str = "SPARROW_TEST_SETUP_LOCK_HOLDER";
    #[cfg(unix)]
    const HOLDER_HOME: &str = "SPARROW_TEST_SETUP_LOCK_HOME";
    #[cfg(unix)]
    const HOLDER_TEST: &str = "runtime::setup_config::tests::setup_lock_holder_helper";

    /// Child-side helper for the cross-process mutual-exclusion test below.
    #[cfg(unix)]
    #[test]
    fn setup_lock_holder_helper() {
        if std::env::var_os(HOLDER_ROLE).is_none() {
            return;
        }
        use std::io::Write;
        let home = std::path::PathBuf::from(std::env::var_os(HOLDER_HOME).unwrap());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let guard = runtime.block_on(prepare_setup_dir_and_lock(&home)).unwrap();
        println!("setup-lock-held");
        std::io::stdout().flush().unwrap();
        // Keep the lock live until the parent closes our stdin.
        let mut sink = Vec::new();
        let _ = std::io::Read::read_to_end(&mut std::io::stdin(), &mut sink);
        drop(guard);
    }

    /// Kills and reaps the helper child even if the parent assertion panics.
    #[cfg(unix)]
    struct HolderChild(std::process::Child);
    #[cfg(unix)]
    impl Drop for HolderChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    // Cross-process mutual exclusion must keep working, and a guard's unlock must
    // never release another process's lock.
    #[cfg(unix)]
    #[test]
    fn setup_lock_rejects_a_live_holder_in_another_process() {
        use std::io::BufRead;
        let home = tempfile::tempdir().unwrap();
        let mut child = HolderChild(
            std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", HOLDER_TEST, "--nocapture"])
                .env(HOLDER_ROLE, "1")
                .env(HOLDER_HOME, home.path())
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut stdout = std::io::BufReader::new(child.0.stdout.take().unwrap());
        let mut line = String::new();
        loop {
            line.clear();
            assert!(
                stdout.read_line(&mut line).unwrap() > 0,
                "setup lock holder exited before taking the lock"
            );
            if line.contains("setup-lock-held") {
                break;
            }
        }

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let error = runtime
            .block_on(prepare_setup_dir_and_lock(home.path()))
            .err()
            .expect("a live holder in another process must exclude this wizard");
        assert!(
            error
                .to_string()
                .contains("Another setup is saving configuration")
        );

        // Unlocking a descriptor we never locked must not free the holder's lock.
        let interloper = open_setup_lock(&home.path().join(".config/sparrow"));
        let _ = interloper.unlock();
        assert!(
            runtime
                .block_on(prepare_setup_dir_and_lock(home.path()))
                .is_err(),
            "unlocking a non-owning descriptor released another process's lock"
        );
        drop(interloper);

        // Once the holder exits, the lock is available again.
        drop(child.0.stdin.take());
        assert!(child.0.wait().unwrap().success());
        runtime
            .block_on(prepare_setup_dir_and_lock(home.path()))
            .expect("lock must be released after the holder exits");
    }
}
