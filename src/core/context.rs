//! Instruction, workspace and tool changes are anchored between messages, not mixed into UI history.
use super::{
    mcp::PromptServer, registry::Declaration, session::Session, skills::PromptSkill, tools,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

mod runtime;
pub(crate) use runtime::{
    RUNTIME_CONTEXT_PREFIX, RuntimeContextNotice, RuntimeContextSource, RuntimeContextUpdate,
    runtime_notice,
};

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Workspace {
    pub cwd: String,
    pub git_branch: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Change {
    pub at: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_catalog: Option<Vec<PromptServer>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills: Option<Vec<PromptSkill>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<Workspace>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub added: Vec<Declaration>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<String>,
}
#[cfg(test)]
mod tests;

impl Session {
    /// Record workspace metadata before changing the live fields. Historical prompts
    /// must not inherit a later directory or branch, including after resume/rewind.
    pub fn sync_workspace(&mut self, cwd: String, git_branch: Option<String>) {
        let workspace = Workspace { cwd, git_branch };
        if self.messages.is_empty() {
            self.initial_workspace = Some(workspace.clone());
            for change in &mut self.context_changes {
                if change.at == 0 {
                    change.workspace = None;
                }
            }
        } else {
            if self.initial_workspace.is_none() {
                // Legacy sessions may have directory history but no branch history.
                // Preserve known directories; never invent an earlier branch.
                self.initial_workspace = Some(Workspace {
                    cwd: self.cwd_at(0).into(),
                    git_branch: self.git_branch_at(0).map(str::to_owned),
                });
            }
            let at = self.messages.len();
            if self.cwd_at(at) != workspace.cwd
                || self.git_branch_at(at) != workspace.git_branch.as_deref()
            {
                self.context_changes.push(Change {
                    at,
                    workspace: Some(workspace.clone()),
                    ..Change::default()
                });
            }
        }
        self.cwd = workspace.cwd;
        self.git_branch = workspace.git_branch;
    }

    pub fn instructions_at(&self, at: usize) -> &str {
        self.context_changes
            .iter()
            .rev()
            .find(|change| change.at <= at && change.instructions.is_some())
            .and_then(|change| change.instructions.as_deref())
            .unwrap_or_else(|| {
                self.initial_instructions
                    .as_deref()
                    .unwrap_or(&self.instructions)
            })
    }
    pub fn tools_at(&self, at: usize) -> Vec<Declaration> {
        let mut tools: BTreeMap<_, _> = self
            .initial_tools
            .clone()
            .unwrap_or_else(tools::definitions)
            .into_iter()
            .map(|tool| (tool.name.clone(), tool))
            .collect();
        for change in self.context_changes.iter().filter(|change| change.at <= at) {
            for name in &change.removed {
                tools.remove(name);
            }
            for tool in &change.added {
                tools.insert(tool.name.clone(), tool.clone());
            }
        }
        // Keep built-in declaration order stable, then deterministic MCP aliases.
        let mut ordered = Vec::new();
        for tool in tools::definitions() {
            if let Some(tool) = tools.remove(&tool.name) {
                ordered.push(tool);
            }
        }
        ordered.extend(tools.into_values());
        ordered
    }
    // Resolve saved metadata at the call's position without cloning tool schemas.
    pub fn tool_declaration_at(&self, name: &str, at: usize) -> Option<&Declaration> {
        for change in self
            .context_changes
            .iter()
            .rev()
            .filter(|change| change.at <= at)
        {
            if let Some(tool) = change.added.iter().find(|tool| tool.name == name) {
                return Some(tool);
            }
            if change.removed.iter().any(|removed| removed == name) {
                return None;
            }
        }
        self.initial_tools
            .as_ref()?
            .iter()
            .find(|tool| tool.name == name)
    }
    pub fn current_tools(&self) -> Vec<Declaration> {
        self.tools_at(self.messages.len())
    }
    /// The recorded server directory at `at`, for history and catalog notices.
    /// A catalog change never re-emits the prompt by itself.
    pub fn mcp_catalog_at(&self, at: usize) -> &[PromptServer] {
        self.context_changes
            .iter()
            .rev()
            .find(|change| change.at <= at && change.mcp_catalog.is_some())
            .and_then(|change| change.mcp_catalog.as_deref())
            .unwrap_or(&self.initial_mcp_catalog)
    }
    /// Record a server directory transition. The prompt is rebuilt only at
    /// instruction or workspace boundaries; catalog changes are emitted as
    /// separate user messages without rewriting the system prompt.
    pub fn sync_mcp_catalog(&mut self, catalog: Vec<PromptServer>) -> bool {
        if self.mcp_catalog_at(self.messages.len()) == catalog {
            return false;
        }
        if self.messages.is_empty() {
            self.initial_mcp_catalog = catalog;
        } else {
            self.context_changes.push(Change {
                at: self.messages.len(),
                mcp_catalog: Some(catalog),
                ..Change::default()
            });
        }
        true
    }
    /// The recorded model-invocable skills at `at`, for history and skill updates.
    /// A skills change never re-emits the system prompt.
    pub fn skills_at(&self, at: usize) -> &[PromptSkill] {
        self.context_changes
            .iter()
            .rev()
            .find(|change| change.at <= at && change.skills.is_some())
            .and_then(|change| change.skills.as_deref())
            .unwrap_or(&self.initial_skills)
    }
    /// Record a skill directory transition without rewriting the system prompt.
    pub fn sync_skills(&mut self, skills: Vec<PromptSkill>) -> bool {
        if self.skills_at(self.messages.len()) == skills {
            return false;
        }
        if self.messages.is_empty() {
            self.initial_skills = skills;
        } else {
            self.context_changes.push(Change {
                at: self.messages.len(),
                skills: Some(skills),
                ..Change::default()
            });
        }
        true
    }
    pub fn sync_instructions(&mut self, instructions: String) -> bool {
        if self.instructions == instructions {
            return false;
        }
        if !self.messages.is_empty() {
            if self.initial_instructions.is_none() {
                self.initial_instructions = Some(self.instructions.clone());
            }
            self.context_changes.push(Change {
                at: self.messages.len(),
                instructions: Some(instructions.clone()),
                ..Change::default()
            });
        }
        self.instructions = instructions;
        true
    }
    pub fn sync_tools(&mut self, tools: Vec<Declaration>) -> bool {
        let current = self.current_tools();
        // tools_at canonicalizes declaration order; only catalog contents can
        // change here, not the order supplied by discovery or configuration.
        if current.len() == tools.len() && current.iter().all(|tool| tools.contains(tool)) {
            return false;
        }
        if self.messages.is_empty() {
            self.initial_tools = Some(tools);
            return true;
        }
        // A live session appends the delta at this boundary. The system prompt
        // and every earlier request prefix stay unchanged.
        let removed = current
            .iter()
            .filter(|old| !tools.contains(old))
            .map(|old| old.name.clone())
            .collect();
        let added = tools
            .into_iter()
            .filter(|new| !current.contains(new))
            .collect();
        self.context_changes.push(Change {
            at: self.messages.len(),
            added,
            removed,
            ..Change::default()
        });
        true
    }
}
