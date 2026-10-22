//! Bundled Codex metadata composed with explicit user overrides.
use super::{
    auth,
    config::{ImageLimits, ImageResize, InputLimits, Model, Models, Provider},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::HashSet;

const API: &str = "openai-codex-responses";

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
        "autoCompactTokenLimit",
        "effectiveContextWindowPercent",
        "remoteCompaction",
    ] {
        if let Some(value) = value.get(key) {
            model[key] = value.clone();
        }
    }
    // The catalog map overrides standard levels. null disables a level; "none" maps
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
pub fn compose(overrides: &Value) -> Result<Models> {
    let codex = builtin();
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
                    let mut model = user.clone();
                    // New models on the built-in Codex adapter inherit its default;
                    // explicit null still disables remote compaction for a model.
                    model
                        .as_object_mut()
                        .context("Invalid Codex model")?
                        .entry("remoteCompaction")
                        .or_insert_with(|| json!("codex-v2"));
                    models.push(model);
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

#[cfg(test)]
#[path = "model_catalog_test.rs"]
mod tests;
