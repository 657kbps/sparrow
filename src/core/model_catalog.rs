//! Public Codex metadata: bundled -> cached/remote -> explicit user overrides.
//! Catalog traffic has its own client and never receives subscription credentials.
use super::{
    auth,
    config::{CatalogConfig, ImageLimits, ImageResize, InputLimits, Model, Models, Provider},
};
use anyhow::{Context, Result, ensure};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};
use tokio::{io::AsyncReadExt, sync::Mutex};
use tokio_util::sync::CancellationToken;

pub const BASE_URL: &str = "https://pi.dev";
pub const REFRESH_INTERVAL: Duration = Duration::from_secs(4 * 60 * 60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(4);
const FAILURE_BACKOFF: Duration = Duration::from_secs(5 * 60);
const MAX_BYTES: usize = 2 * 1024 * 1024;
const API: &str = "openai-codex-responses";

pub fn cache_path(home: &Path) -> PathBuf {
    home.join(".cache/sparrow/models/openai-codex.json")
}
pub fn endpoint(settings: &CatalogConfig) -> Result<reqwest::Url> {
    let url = reqwest::Url::parse(&settings.base_url).context("Invalid modelCatalog baseUrl")?;
    ensure!(
        matches!(url.scheme(), "https" | "http")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "modelCatalog baseUrl must be an HTTP(S) URL without credentials, query or fragment"
    );
    Ok(url.join("/api/models/providers/openai-codex")?)
}
fn known_fields(value: &Value, schema: Value) -> Value {
    let mut result = json!({});
    if let Some(fields) = schema.as_object() {
        for key in fields.keys() {
            if let Some(value) = value.get(key) {
                result[key] = value.clone();
            }
        }
    }
    result
}
fn normalize(value: &Value) -> Result<Model> {
    ensure!(value.is_object(), "Invalid catalog model");
    ensure!(
        value.get("api").is_none_or(|api| api == API)
            && value
                .get("provider")
                .is_none_or(|provider| provider == auth::PROVIDER),
        "Unexpected catalog provider/API"
    );
    let mut model = json!({});
    for key in [
        "id",
        "name",
        "reasoning",
        "input",
        "contextWindow",
        "maxTokens",
    ] {
        if let Some(value) = value.get(key) {
            model[key] = value.clone();
        }
    }
    // Pi's map overrides standard levels. null disables a level; "none" maps
    // to Sparrow's protocol-neutral "off". Extended levels need explicit opt-in.
    let mut mapping = json!({});
    if value["reasoning"] == true {
        mapping =
            json!({"off":"off","minimal":"minimal","low":"low","medium":"medium","high":"high"});
    }
    if let Some(overrides) = value.get("thinkingLevelMap") {
        let overrides = overrides
            .as_object()
            .context("Invalid catalog thinkingLevelMap")?;
        for (level, effort) in overrides {
            ensure!(
                ["off", "minimal", "low", "medium", "high", "xhigh", "max"]
                    .contains(&level.as_str()),
                "Unknown catalog thinking level"
            );
            mapping[level] = if effort == "none" {
                json!("off")
            } else {
                effort.clone()
            };
        }
    }
    model["thinkingLevelMap"] = mapping;
    if let Some(limits) = value.get("inputLimits") {
        ensure!(limits.is_object(), "Invalid catalog inputLimits");
        let mut limits = known_fields(limits, serde_json::to_value(InputLimits::default())?);
        if let Some(images) = limits.get_mut("images").filter(|images| !images.is_null()) {
            ensure!(images.is_object(), "Invalid catalog image limits");
            *images = known_fields(images, serde_json::to_value(ImageLimits::default())?);
            if let Some(resize) = images.get_mut("resize").filter(|resize| !resize.is_null()) {
                ensure!(resize.is_object(), "Invalid catalog image resize");
                *resize = known_fields(resize, serde_json::to_value(ImageResize::default())?);
            }
        }
        model["inputLimits"] = limits;
    }
    let model: Model = serde_json::from_value(model)
        .map_err(|_| anyhow::anyhow!("Invalid catalog model fields"))?;
    model.validate()?;
    Ok(model)
}
fn parse(value: Value) -> Result<Vec<Model>> {
    let entries = value.get("models").unwrap_or(&value);
    let entries: Vec<_> = match entries {
        Value::Array(entries) => entries.iter().collect(),
        Value::Object(entries) => entries.values().collect(),
        _ => anyhow::bail!("Invalid model catalog"),
    };
    ensure!(
        !entries.is_empty() && entries.len() <= 1024,
        "Invalid model catalog size"
    );
    let mut ids = HashSet::new();
    entries
        .into_iter()
        .map(|entry| {
            let model = normalize(entry)?;
            ensure!(ids.insert(model.id.clone()), "Duplicate catalog model ID");
            Ok(model)
        })
        .collect()
}
pub fn builtin() -> Provider {
    Provider {
        rig_provider: Some("chatgpt".into()),
        api: API.into(),
        base_url: "https://chatgpt.com/backend-api/codex".into(),
        api_key: None,
        auth_path: None,
        models: parse(
            serde_json::from_str(include_str!("../../assets/models.builtin.json"))
                .expect("Bundled catalog JSON"),
        )
        .expect("Valid bundled catalog"),
    }
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Cached {
    version: u32,
    source: String,
    checked_at: u64,
    etag: Option<String>,
    models: Vec<Model>,
}
async fn cached(home: &Path, source: &str) -> Option<Cached> {
    let operation = async {
        let file = tokio::fs::File::open(cache_path(home)).await?;
        let mut bytes = Vec::new();
        file.take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .await?;
        ensure!(bytes.len() <= MAX_BYTES, "Catalog cache is too large");
        let cached: Cached = serde_json::from_slice(&bytes).context("Invalid catalog cache")?;
        ensure!(
            cached.version == 1
                && cached.source == source
                && !cached.models.is_empty()
                && cached.models.len() <= 1024,
            "Invalid catalog cache identity"
        );
        let mut ids = HashSet::new();
        for model in &cached.models {
            model.validate()?;
            ensure!(ids.insert(&model.id), "Duplicate cached model ID");
        }
        Ok::<_, anyhow::Error>(cached)
    };
    // Cache corruption, missing files and old schemas must never block startup.
    operation.await.ok()
}
async fn persist(home: &Path, cached: &Cached) -> Result<()> {
    let path = cache_path(home);
    let directory = path.parent().context("Missing catalog cache directory")?;
    let mut builder = tokio::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(directory).await?;
    let bytes = serde_json::to_vec_pretty(cached)?;
    ensure!(
        bytes.len() <= MAX_BYTES,
        "Normalized model catalog is too large"
    );
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    std::io::Write::write_all(&mut file, &bytes)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}
/// Deep-merges user fields into a catalog entry. `thinkingLevelMap` is the one
/// exception: a user map describes a model's levels completely, so it replaces
/// the catalog map instead of merging into it. Otherwise a partial map could
/// never remove a level inherited from the built-in catalog.
fn merge_object(base: &mut Value, overrides: &Value) {
    if let (Some(base), Some(overrides)) = (base.as_object_mut(), overrides.as_object()) {
        for (key, value) in overrides {
            if key == "thinkingLevelMap" {
                base.insert(key.clone(), value.clone());
            } else if let Some(previous) = base.get_mut(key) {
                merge_object(previous, value);
            } else {
                base.insert(key.clone(), value.clone());
            }
        }
    } else {
        *base = overrides.clone();
    }
}
/// Only Codex is built in. Other user-defined providers retain their existing
/// replace/remove semantics, endpoints and credential settings.
pub async fn compose(home: &Path, settings: &CatalogConfig, overrides: &Value) -> Result<Models> {
    let source = endpoint(settings)?.to_string();
    let mut codex = builtin();
    if let Some(cached) = cached(home, &source).await {
        for model in cached.models {
            if let Some(previous) = codex
                .models
                .iter_mut()
                .find(|previous| previous.id == model.id)
            {
                *previous = model;
            } else {
                codex.models.push(model);
            }
        }
    }
    let mut document = overrides.clone();
    let providers = document
        .get_mut("providers")
        .and_then(Value::as_object_mut)
        .context("models.json must contain a providers object")?;
    let mut base = serde_json::to_value(codex)?;
    if let Some(user) = providers.get(auth::PROVIDER) {
        ensure!(
            user.is_object(),
            "Invalid OpenAI Codex provider configuration"
        );
        // An explicitly different protocol is a custom provider, not an overlay.
        if user.get("api").is_some_and(|api| api != API) {
            let mut models: Models = serde_json::from_value(document)
                .map_err(|_| anyhow::anyhow!("Invalid model configuration fields"))?;
            models.overrides = overrides.clone();
            return Ok(models);
        }
        let mut provider_fields = user.clone();
        let user_models = provider_fields
            .as_object_mut()
            .unwrap()
            .shift_remove("models");
        merge_object(&mut base, &provider_fields);
        if let Some(user_models) = user_models {
            let user_models = user_models
                .as_array()
                .context("Invalid Codex models array")?;
            let models = base["models"]
                .as_array_mut()
                .context("Invalid Codex model catalog")?;
            let mut ids = HashSet::new();
            for user in user_models {
                let id = user["id"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .context("Missing Codex model ID")?;
                ensure!(ids.insert(id), "Duplicate user Codex model ID");
                if let Some(previous) = models.iter_mut().find(|previous| previous["id"] == id) {
                    merge_object(previous, user);
                } else {
                    models.push(user.clone());
                }
            }
        }
    }
    providers.insert(auth::PROVIDER.into(), base);
    let mut models: Models = serde_json::from_value(document)
        .map_err(|_| anyhow::anyhow!("Invalid model configuration fields"))?;
    models.overrides = overrides.clone();
    Ok(models)
}
#[derive(Default)]
struct RefreshState {
    source: String,
    last_attempt: Option<Instant>,
    last_error: Option<String>,
    changed: bool,
}
pub struct Catalog {
    client: reqwest::Client,
    network: bool,
    state: Mutex<RefreshState>,
    epoch: AtomicU64,
}
impl Catalog {
    pub fn new(network: bool) -> Result<Self> {
        Ok(Self {
            client: reqwest::Client::builder()
                .timeout(REQUEST_TIMEOUT)
                .connect_timeout(REQUEST_TIMEOUT)
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            network,
            state: Mutex::new(RefreshState::default()),
            epoch: AtomicU64::new(0),
        })
    }
    pub fn network_enabled(&self) -> bool {
        self.network
    }
    pub async fn refresh(
        &self,
        home: &Path,
        settings: &CatalogConfig,
        force: bool,
        cancel: &CancellationToken,
    ) -> Result<bool> {
        if !settings.enabled || !self.network {
            return Ok(false);
        }
        let source = endpoint(settings)?.to_string();
        let epoch = self.epoch.load(Ordering::Acquire);
        let operation = async {
            let mut state = self.state.lock().await;
            // Concurrent callers share a completed check, including its failure.
            if state.source == source && self.epoch.load(Ordering::Acquire) != epoch {
                return match &state.last_error {
                    Some(error) => Err(anyhow::anyhow!(error.clone())),
                    None => Ok(state.changed),
                };
            }
            let stored = cached(home, &source).await;
            let now = super::session::now();
            if !force
                && (stored.as_ref().is_some_and(|stored| {
                    stored.checked_at <= now
                        && now - stored.checked_at < REFRESH_INTERVAL.as_millis() as u64
                }) || (state.source == source
                    && state.last_error.is_some()
                    && state
                        .last_attempt
                        .is_some_and(|attempt| attempt.elapsed() < FAILURE_BACKOFF)))
            {
                return Ok(false);
            }
            let result = self.fetch(home, &source, stored).await;
            state.source = source;
            state.last_attempt = Some(Instant::now());
            state.changed = result.as_ref().copied().unwrap_or(false);
            state.last_error = result.as_ref().err().map(ToString::to_string);
            self.epoch.fetch_add(1, Ordering::Release);
            result
        };
        tokio::select! {
            biased;
            _ = cancel.cancelled() => anyhow::bail!("Model catalog refresh cancelled"),
            result = operation => result,
        }
    }
    async fn fetch(&self, home: &Path, source: &str, stored: Option<Cached>) -> Result<bool> {
        let mut request = self
            .client
            .get(source)
            .header("accept", "application/json")
            .header("user-agent", concat!("sparrow/", env!("CARGO_PKG_VERSION")));
        if let Some(etag) = stored.as_ref().and_then(|stored| stored.etag.as_ref()) {
            request = request.header("if-none-match", etag);
        }
        let response = request
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("Model catalog connection/timeout failure"))?;
        if response.status() == reqwest::StatusCode::NOT_MODIFIED {
            let mut stored = stored.context("Catalog returned 304 without a valid cached body")?;
            stored.checked_at = super::session::now();
            persist(home, &stored).await?;
            return Ok(false);
        }
        ensure!(
            response.status().is_success(),
            "Model catalog request failed: HTTP {}",
            response.status().as_u16()
        );
        ensure!(
            response
                .content_length()
                .is_none_or(|size| size <= MAX_BYTES as u64),
            "Model catalog response is too large"
        );
        let etag = response
            .headers()
            .get("etag")
            .and_then(|etag| etag.to_str().ok())
            .map(String::from);
        let mut bytes = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| anyhow::anyhow!("Model catalog response read failed"))?;
            ensure!(
                bytes.len().saturating_add(chunk.len()) <= MAX_BYTES,
                "Model catalog response is too large"
            );
            bytes.extend_from_slice(&chunk);
        }
        let models = parse(serde_json::from_slice(&bytes).context("Invalid model catalog JSON")?)?;
        let changed = stored.as_ref().is_none_or(|stored| {
            serde_json::to_value(&stored.models).ok() != serde_json::to_value(&models).ok()
        });
        persist(
            home,
            &Cached {
                version: 1,
                source: source.into(),
                checked_at: super::session::now(),
                etag,
                models,
            },
        )
        .await?;
        Ok(changed)
    }
}

#[cfg(test)]
#[path = "model_catalog_test.rs"]
mod tests;
