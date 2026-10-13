//! User-owned subagent profiles: Markdown prompts with YAML frontmatter, as in
//! pi-subagents. Unknown fields fail explicitly; unsupported tool/security
//! settings must not silently turn into an unrestricted agent.
use super::config::{Config, Models, Selection};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{collections::BTreeSet, path::Path};

#[derive(Clone, Debug)]
pub(crate) struct Definition {
    pub name: String,
    pub display_name: String,
    pub description: String,
    pub model: Option<String>,
    pub thinking: Option<String>,
    pub prompt: String,
    pub replace_prompt: bool,
}
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Frontmatter {
    name: Option<String>,
    #[serde(alias = "displayName")]
    display_name: Option<String>,
    description: Option<String>,
    model: Option<String>,
    #[serde(alias = "thinking_level", alias = "thinkingLevel")]
    thinking: Option<String>,
    prompt_mode: Option<String>,
}
impl Definition {
    pub fn selection(
        &self,
        config: &Config,
        models: &Models,
        parent: &Selection,
    ) -> Result<Selection> {
        let (provider, model) = if let Some(reference) = &self.model {
            // A qualified reference has precedence over coincidentally equal
            // bare IDs in another provider (model IDs may themselves contain /).
            if let Some((provider, id)) = reference.split_once('/')
                && models.providers.contains_key(provider)
            {
                let model = models.find(provider, id).with_context(|| {
                    format!("Agent {} model is not configured: {reference}", self.name)
                })?;
                (provider, model.id.as_str())
            } else {
                let matches: Vec<_> = models
                    .providers
                    .iter()
                    .flat_map(|(provider, value)| {
                        value.models.iter().filter_map(move |model| {
                            (reference == &model.id)
                                .then_some((provider.as_str(), model.id.as_str()))
                        })
                    })
                    .collect();
                ensure!(
                    matches.len() == 1,
                    "Agent {} model must resolve to exactly one configured model: {reference}",
                    self.name
                );
                matches[0]
            }
        } else {
            (parent.provider.as_str(), parent.model.id.as_str())
        };
        let selected_model = models
            .find(provider, model)
            .context("Agent model unavailable")?;
        if let Some(thinking) = &self.thinking {
            ensure!(
                selected_model.levels().contains(thinking),
                "Agent {} has unsupported thinking level {thinking} for {provider}/{model}",
                self.name
            );
        }
        let inherited = selected_model
            .levels()
            .contains(&parent.thinking)
            .then_some(parent.thinking.as_str());
        models.select(
            config,
            provider,
            model,
            self.thinking.as_deref().or(inherited),
        )
    }
    pub fn instructions(&self, parent: &str) -> String {
        if self.replace_prompt {
            self.prompt.clone()
        } else if self.prompt.is_empty() {
            parent.into()
        } else {
            format!(
                "{parent}\n\nSubagent {} instructions:\n{}",
                self.name, self.prompt
            )
        }
    }
}

pub(crate) async fn load(home: &Path) -> Result<Vec<Definition>> {
    let directory = home.join(".config/sparrow/agents");
    let mut entries = match tokio::fs::read_dir(&directory).await {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(error) => return Err(error).context("Cannot read subagent profiles"),
    };
    let mut files = Vec::new();
    while let Some(entry) = entries.next_entry().await? {
        let path = entry.path();
        if entry.file_type().await?.is_file()
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        {
            files.push(path);
        }
    }
    files.sort();
    ensure!(
        files.len() <= 64,
        "At most 64 custom agent profiles are supported"
    );
    let mut agents = Vec::new();
    let mut names = BTreeSet::new();
    for path in files {
        ensure!(
            tokio::fs::metadata(&path).await?.len() <= 256 * 1024,
            "Agent file is too large: {}",
            path.display()
        );
        let text = tokio::fs::read_to_string(&path).await?;
        let text = text.replace("\r\n", "\n");
        let (frontmatter, body) = super::prompts::split_frontmatter(&text);
        ensure!(
            !text.starts_with("---\n") || frontmatter.is_some(),
            "Unterminated agent frontmatter: {}",
            path.display()
        );
        let metadata: Frontmatter = frontmatter
            .filter(|frontmatter| !frontmatter.trim().is_empty())
            .map(serde_yaml_ng::from_str)
            .transpose()
            .with_context(|| format!("Invalid agent profile: {}", path.display()))?
            .unwrap_or_default();
        let name = metadata
            .name
            .unwrap_or_else(|| path.file_stem().unwrap().to_string_lossy().into_owned());
        ensure!(
            !name.is_empty()
                && name == name.trim()
                && name.len() <= 80
                && !name.chars().any(|c| c.is_control() || c == ':'),
            "Invalid agent name in {}",
            path.display()
        );
        ensure!(
            names.insert(name.to_lowercase()),
            "Duplicate agent name: {name}"
        );
        let replace_prompt = match metadata.prompt_mode.as_deref().unwrap_or("append") {
            "append" => false,
            "replace" => true,
            _ => anyhow::bail!("Agent {name}: prompt_mode must be append or replace"),
        };
        let display_name = metadata.display_name.unwrap_or_else(|| name.clone());
        let description = metadata.description.unwrap_or_else(|| name.clone());
        ensure!(
            display_name.len() <= 200 && description.len() <= 1000,
            "Agent {name} metadata is too long"
        );
        for value in [&metadata.model, &metadata.thinking].into_iter().flatten() {
            ensure!(
                !value.trim().is_empty() && value.len() <= 4096,
                "Agent {name} has an invalid model/thinking setting"
            );
        }
        agents.push(Definition {
            name,
            display_name,
            description,
            model: metadata.model,
            thinking: metadata.thinking,
            prompt: body.trim().into(),
            replace_prompt,
        });
    }
    Ok(agents)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn model_resolution_is_exact_unique_and_explicit_thinking_never_silently_clamps() {
        let models: Models = serde_json::from_value(serde_json::json!({"providers":{
            "one":{"api":"openai-completions","baseUrl":"http://localhost/v1","models":[{"id":"shared","name":"Reasoning","reasoning":true,"contextWindow":100000,"maxTokens":4096}]},
            "two":{"api":"openai-completions","baseUrl":"http://localhost/v1","models":[{"id":"shared","name":"Duplicate","reasoning":false,"contextWindow":100000,"maxTokens":4096},{"id":"unique","name":"Non-reasoning","reasoning":false,"contextWindow":100000,"maxTokens":4096}]}
        }})).unwrap();
        let config = Config::default();
        let parent = models
            .select(&config, "one", "shared", Some("high"))
            .unwrap();
        let mut agent = Definition {
            name: "reviewer".into(),
            display_name: "Reviewer".into(),
            description: String::new(),
            model: None,
            thinking: None,
            prompt: String::new(),
            replace_prompt: false,
        };
        assert_eq!(
            agent.selection(&config, &models, &parent).unwrap().thinking,
            "high"
        );
        agent.model = Some("shared".into());
        assert!(agent.selection(&config, &models, &parent).is_err());
        agent.model = Some("one/shared".into());
        assert_eq!(
            agent.selection(&config, &models, &parent).unwrap().thinking,
            "high"
        );
        agent.model = Some("unique".into());
        assert_eq!(
            agent.selection(&config, &models, &parent).unwrap().provider,
            "two"
        );
        assert_eq!(
            agent.selection(&config, &models, &parent).unwrap().thinking,
            "off"
        );
        agent.thinking = Some("high".into());
        assert!(agent.selection(&config, &models, &parent).is_err());
        agent.model = Some("unknown/model".into());
        assert!(agent.selection(&config, &models, &parent).is_err());
    }

    #[test]
    fn qualified_models_win_over_bare_namespaced_ids_and_never_fall_back_to_other_providers() {
        let models: Models = serde_json::from_value(serde_json::json!({"providers":{
            "one":{"api":"openai-completions","baseUrl":"http://localhost/v1","models":[{"id":"org/model","name":"Qualified","reasoning":false,"contextWindow":100000,"maxTokens":4096}]},
            "two":{"api":"openai-completions","baseUrl":"http://localhost/v1","models":[{"id":"one/org/model","name":"Namespaced","reasoning":false,"contextWindow":100000,"maxTokens":4096},{"id":"org/model","name":"Ambiguous","reasoning":false,"contextWindow":100000,"maxTokens":4096},{"id":"one/missing","name":"Wrong provider","reasoning":false,"contextWindow":100000,"maxTokens":4096}]}
        }})).unwrap();
        let config = Config::default();
        let parent = models.select(&config, "one", "org/model", None).unwrap();
        let mut agent = Definition {
            name: "reviewer".into(),
            display_name: "Reviewer".into(),
            description: String::new(),
            model: Some("one/org/model".into()),
            thinking: None,
            prompt: String::new(),
            replace_prompt: false,
        };
        let selection = agent.selection(&config, &models, &parent).unwrap();
        assert_eq!(selection.provider, "one");
        assert_eq!(selection.model.id, "org/model");
        agent.model = Some("org/model".into());
        assert!(agent.selection(&config, &models, &parent).is_err());
        agent.model = Some("one/missing".into());
        assert!(agent.selection(&config, &models, &parent).is_err());
    }

    #[tokio::test]
    async fn profiles_use_yaml_names_prompts_and_strict_fields() {
        let home = tempfile::tempdir().unwrap();
        assert!(load(home.path()).await.unwrap().is_empty());
        let directory = home.path().join(".config/sparrow/agents");
        tokio::fs::create_dir_all(&directory).await.unwrap();
        let path = directory.join("review.md");
        tokio::fs::write(&path, "---\nname: audit\ndisplay_name: Security reviewer\ndescription: Review code\nmodel: test/model\nthinking: high\n---\nCheck security.\n").await.unwrap();
        let agents = load(home.path()).await.unwrap();
        assert_eq!(agents[0].name, "audit");
        assert_eq!(agents[0].thinking.as_deref(), Some("high"));
        assert!(
            agents[0]
                .instructions("parent")
                .contains("parent\n\nSubagent audit instructions:")
        );
        tokio::fs::write(
            &path,
            "---\nname: audit\nprompt_mode: replace\n---\nOnly this.",
        )
        .await
        .unwrap();
        assert_eq!(
            load(home.path()).await.unwrap()[0].instructions("parent"),
            "Only this."
        );
        tokio::fs::write(directory.join("duplicate.md"), "---\nname: AUDIT\n---\n")
            .await
            .unwrap();
        assert!(load(home.path()).await.is_err());
        tokio::fs::remove_file(directory.join("duplicate.md"))
            .await
            .unwrap();
        tokio::fs::write(&path, "---\n---\nPrompt without metadata.")
            .await
            .unwrap();
        let profile = load(home.path()).await.unwrap().remove(0);
        assert_eq!(profile.name, "review");
        assert_eq!(profile.prompt, "Prompt without metadata.");
        for text in [
            "---\nname: ' trailing '\n---\n",
            "---\ntools: read\n---\n",
            "---\nname: never closed",
            "---\nthinking: [42]\n---\n",
        ] {
            tokio::fs::write(&path, text).await.unwrap();
            assert!(load(home.path()).await.is_err(), "{text}");
        }
    }
}
