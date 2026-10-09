//! Pi-style model patterns for startup defaults and Ctrl+P cycling.
//! The full catalog is retained: scopes do not remove auxiliary or resumed models.
use super::config::{Config, Model, Models, Selection};
use crate::logging::{Level, log};
use anyhow::{Context, Result, ensure};
use globset::GlobBuilder;
use regex::Regex;
use serde_json::json;
use std::{collections::HashSet, sync::OnceLock};

type Candidate<'a> = (&'a str, &'a Model);
const LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];
fn exact<'a>(pattern: &str, candidates: &[Candidate<'a>]) -> Option<Candidate<'a>> {
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return None;
    }
    let matches: Vec<_> = candidates
        .iter()
        .copied()
        .filter(|(provider, model)| {
            format!("{provider}/{}", model.id).eq_ignore_ascii_case(pattern)
        })
        .collect();
    if matches.len() == 1 {
        return Some(matches[0]);
    }
    if let Some((provider, id)) = pattern.split_once('/') {
        let matches: Vec<_> = candidates
            .iter()
            .copied()
            .filter(|(name, model)| {
                name.eq_ignore_ascii_case(provider.trim())
                    && model.id.eq_ignore_ascii_case(id.trim())
            })
            .collect();
        if matches.len() == 1 {
            return Some(matches[0]);
        }
    }
    let matches: Vec<_> = candidates
        .iter()
        .copied()
        .filter(|(_, model)| model.id.eq_ignore_ascii_case(pattern))
        .collect();
    (matches.len() == 1).then(|| matches[0])
}
fn partial<'a>(pattern: &str, candidates: &[Candidate<'a>]) -> Option<Candidate<'a>> {
    if pattern.trim().is_empty() {
        return None;
    }
    if let Some(model) = exact(pattern, candidates) {
        return Some(model);
    }
    let pattern = pattern.to_lowercase();
    let mut matches: Vec<_> = candidates
        .iter()
        .copied()
        .filter(|(_, model)| {
            model.id.to_lowercase().contains(&pattern)
                || model.name.to_lowercase().contains(&pattern)
        })
        .collect();
    static DATE: OnceLock<Regex> = OnceLock::new();
    let date = DATE.get_or_init(|| Regex::new(r"-\d{8}$").expect("Date suffix regex"));
    // Aliases before dated versions, then latest ID, preserving provider order on ties.
    matches.sort_by(|(_, a), (_, b)| {
        date.is_match(&a.id)
            .cmp(&date.is_match(&b.id))
            .then_with(|| b.id.cmp(&a.id))
    });
    matches.first().copied()
}
fn plain<'a>(
    pattern: &str,
    candidates: &[Candidate<'a>],
    index: usize,
) -> Option<(Candidate<'a>, Option<String>)> {
    let mut reference = pattern;
    let mut thinking = None;
    let mut invalid = false;
    loop {
        if let Some(model) = partial(reference, candidates) {
            if invalid {
                log(
                    Level::Warn,
                    "Invalid thinking suffix in enabledModels; using model default",
                    json!({"patternIndex":index}),
                );
            }
            return Some((model, if invalid { None } else { thinking }));
        }
        let (prefix, suffix) = reference.rsplit_once(':')?;
        if LEVELS.contains(&suffix) {
            thinking = Some(suffix.into());
        } else {
            invalid = true;
        }
        reference = prefix;
    }
}
pub(super) fn resolve(models: &Models, config: &Config) -> Result<Vec<Selection>> {
    ensure!(
        config.enabled_models.len() <= 1024
            && config
                .enabled_models
                .iter()
                .all(|pattern| pattern.len() <= 4096),
        "enabledModels is too large"
    );
    let candidates: Vec<_> = models
        .providers
        .iter()
        .flat_map(|(provider, value)| {
            value
                .models
                .iter()
                .map(move |model| (provider.as_str(), model))
        })
        .collect();
    let mut selected = Vec::new();
    let mut seen = HashSet::new();
    for (index, pattern) in config.enabled_models.iter().enumerate() {
        let mut matches = Vec::new();
        if pattern.contains(['*', '?', '[']) {
            let (pattern, thinking) = pattern
                .rsplit_once(':')
                .filter(|(_, suffix)| LEVELS.contains(suffix))
                .map_or((pattern.as_str(), None), |(pattern, suffix)| {
                    (pattern, Some(suffix.to_string()))
                });
            if let Some(model) = exact(pattern, &candidates) {
                matches.push((model, thinking));
            } else {
                let glob = GlobBuilder::new(pattern)
                    .case_insensitive(true)
                    .literal_separator(true)
                    .backslash_escape(true)
                    .build()
                    .with_context(|| format!("Invalid enabledModels glob at index {index}"))?
                    .compile_matcher();
                matches.extend(
                    candidates
                        .iter()
                        .copied()
                        .filter(|(provider, model)| {
                            glob.is_match(format!("{provider}/{}", model.id))
                                || glob.is_match(&model.id)
                        })
                        .map(|model| (model, thinking.clone())),
                );
            }
        } else if let Some(model) = plain(pattern, &candidates, index) {
            matches.push(model);
        }
        if matches.is_empty() {
            log(
                Level::Warn,
                "No models match enabledModels pattern",
                json!({"patternIndex":index}),
            );
        }
        for ((provider, model), thinking) in matches {
            if seen.insert((provider, model.id.as_str())) {
                selected.push(models.select(config, provider, &model.id, thinking.as_deref())?);
            }
        }
    }
    // Like pi, omitted/empty patterns and scopes with no matches leave cycling
    // unrestricted. No-match warnings distinguish a typo from an empty setting.
    Ok(selected)
}

#[cfg(test)]
#[path = "model_scope_test.rs"]
mod tests;
