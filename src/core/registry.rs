//! Persistent tool declarations, separate from wire formats and host execution.
use super::config::Config;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Grammar {
    pub syntax: String,
    pub definition: String,
    pub input_property: String,
}
impl Grammar {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            matches!(self.syntax.as_str(), "regex" | "lark"),
            "Invalid grammar syntax"
        );
        ensure!(
            !self.definition.trim().is_empty() && self.definition.len() <= 50 * 1024,
            "Invalid grammar definition"
        );
        ensure!(
            !self.input_property.is_empty(),
            "Invalid grammar inputProperty"
        );
        Ok(())
    }
    fn validate_schema(&self, schema: &Value) -> Result<()> {
        self.validate()?;
        ensure!(
            schema["type"] == "object"
                && schema["required"] == json!([self.input_property])
                && schema["properties"][&self.input_property]["type"] == "string",
            "Grammar tools require exactly one required string property matching inputProperty"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum Target {
    Builtin,
    Mcp {
        server: String,
        tool: String,
        source: String,
    },
}
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Declaration {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grammar: Option<Grammar>,
    pub target: Target,
}
impl Declaration {
    pub fn logical_name(&self) -> String {
        match &self.target {
            Target::Builtin => self.name.clone(),
            Target::Mcp { server, tool, .. } => format!("{server}:{tool}"),
        }
    }
}

pub fn configured(mut declarations: Vec<Declaration>, config: &Config) -> Result<Vec<Declaration>> {
    // Validate unknown (not yet discovered) MCP overrides too, without contacting a server.
    for (name, grammar) in &config.tool_grammars {
        ensure!(
            super::tools::definitions()
                .iter()
                .any(|tool| tool.name == *name)
                || name
                    .split_once(':')
                    .is_some_and(|(server, tool)| !server.is_empty() && !tool.is_empty()),
            "Unknown grammar tool; use a built-in name or server:tool"
        );
        grammar.validate()?;
    }
    for declaration in &mut declarations {
        declaration.grammar = config
            .tool_grammars
            .get(&declaration.logical_name())
            .cloned();
        if let Some(grammar) = &declaration.grammar {
            grammar.validate_schema(&declaration.parameters)?;
        }
    }
    Ok(declarations)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn configured_grammars_validate_mapping_and_preserve_json_schema() {
        let mut config = Config::default();
        let grammar = Grammar {
            syntax: "regex".into(),
            definition: "[\\s\\S]+".into(),
            input_property: "command".into(),
        };
        config.tool_grammars.insert("bash".into(), grammar.clone());
        let declarations = configured(super::super::tools::definitions(), &config).unwrap();
        let bash = declarations
            .iter()
            .find(|tool| tool.name == "bash")
            .unwrap();
        assert_eq!(bash.grammar.as_ref(), Some(&grammar));
        assert_eq!(bash.parameters["properties"]["command"]["type"], "string");
        config.tool_grammars.insert("write".into(), grammar);
        assert!(configured(super::super::tools::definitions(), &config).is_err());
    }
}
