//! Immutable task-level ceilings, independent of interactive permission grants.
//! Path ceilings cover built-in file writes, not opaque shell or MCP effects.
use crate::core::{
    permissions,
    registry::{Declaration, Target},
};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Default)]
pub(super) struct ToolScope {
    tools: Option<HashSet<String>>,
    writable_paths: Option<Vec<PathBuf>>,
}

impl ToolScope {
    pub(super) fn new(
        tools: Option<Vec<String>>,
        writable_paths: Option<Vec<String>>,
        inherited: &[Declaration],
        cwd: &Path,
        home: &Path,
    ) -> Result<Self> {
        if let Some(tools) = &tools {
            for name in tools {
                ensure!(
                    !matches!(
                        name.as_str(),
                        "spawn_agent"
                            | "prompt_agent"
                            | "wait_agent"
                            | "view_agent"
                            | "close_agent"
                    ) && inherited
                        .iter()
                        .any(|tool| tool.name == *name && tool.target == Target::Builtin),
                    "Tool is not available to subagents: {name}"
                );
            }
        }
        let writable_paths = writable_paths
            .map(|paths| {
                paths
                    .into_iter()
                    .map(|path| {
                        permissions::canonical(&permissions::resolve(&path, cwd, home))
                            .context("Cannot resolve subagent writable path")
                    })
                    .collect::<Result<Vec<_>>>()
            })
            .transpose()?;
        Ok(Self {
            tools: tools.map(|tools| tools.into_iter().collect()),
            writable_paths,
        })
    }

    pub(super) fn allows_tool(&self, name: &str) -> bool {
        self.tools.as_ref().is_none_or(|tools| tools.contains(name))
    }

    pub(super) fn filter(&self, declarations: &mut Vec<Declaration>) {
        declarations.retain(|tool| {
            self.allows_tool(match &tool.target {
                Target::Builtin => &tool.name,
                Target::Mcp { .. } => "mcp",
            })
        });
    }

    pub(super) fn check(&self, name: &str, args: &Value, cwd: &Path, home: &Path) -> Result<()> {
        ensure!(
            self.allows_tool(name),
            "Tool is outside the subagent tool scope: {name}"
        );
        if matches!(name, "write" | "edit")
            && let Some(roots) = &self.writable_paths
        {
            let path = permissions::canonical(&permissions::resolve(
                args["path"].as_str().context("Missing path")?,
                cwd,
                home,
            ))?;
            ensure!(
                roots
                    .iter()
                    .any(|root| crate::core::sandbox::contains(&path, root)),
                "Path is outside the subagent writable paths"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn scope_filters_tools_and_checks_canonical_write_targets() {
        let directory = tempfile::tempdir().unwrap();
        let cwd = directory.path();
        std::fs::create_dir(cwd.join("allowed")).unwrap();
        std::fs::create_dir(cwd.join("allowed-other")).unwrap();
        let mut declarations = crate::core::tools::definitions();
        let scope = ToolScope::new(
            Some(vec!["read".into(), "write".into()]),
            Some(vec!["allowed".into()]),
            &declarations,
            cwd,
            cwd,
        )
        .unwrap();
        scope.filter(&mut declarations);
        assert_eq!(
            declarations
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            ["read", "write"]
        );
        assert!(
            scope
                .check("read", &json!({"path":"elsewhere"}), cwd, cwd)
                .is_ok()
        );
        assert!(
            scope
                .check("write", &json!({"path":"allowed/new/nested.txt"}), cwd, cwd)
                .is_ok()
        );
        assert!(
            scope
                .check("write", &json!({"path":"allowed/../escape.txt"}), cwd, cwd)
                .is_err()
        );
        assert!(
            scope
                .check("write", &json!({"path":"allowed-other/file"}), cwd, cwd)
                .is_err()
        );
        assert!(
            scope
                .check("bash", &json!({"command":"true"}), cwd, cwd)
                .is_err()
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(cwd.join("allowed-other"), cwd.join("allowed/link"))
                .unwrap();
            assert!(
                scope
                    .check("write", &json!({"path":"allowed/link/file"}), cwd, cwd)
                    .is_err()
            );
            std::fs::remove_file(cwd.join("allowed/link")).unwrap();
            std::os::unix::fs::symlink(cwd.join("missing"), cwd.join("allowed/link")).unwrap();
            assert!(
                scope
                    .check("write", &json!({"path":"allowed/link/file"}), cwd, cwd)
                    .is_err()
            );
        }
    }

    #[test]
    fn empty_scopes_deny_and_unknown_or_nested_tools_are_rejected() {
        let directory = tempfile::tempdir().unwrap();
        let cwd = directory.path();
        let tools = crate::core::tools::definitions();
        let scope = ToolScope::new(Some(vec![]), Some(vec![]), &tools, cwd, cwd).unwrap();
        assert!(
            scope
                .check("read", &json!({"path":"file"}), cwd, cwd)
                .is_err()
        );
        let scope = ToolScope::new(None, Some(vec![]), &tools, cwd, cwd).unwrap();
        assert!(
            scope
                .check("write", &json!({"path":"file"}), cwd, cwd)
                .is_err()
        );
        for name in [
            "unknown",
            "spawn_agent",
            "prompt_agent",
            "wait_agent",
            "view_agent",
            "close_agent",
            "web_search",
        ] {
            assert!(ToolScope::new(Some(vec![name.into()]), None, &tools, cwd, cwd).is_err());
        }
        assert!(
            ToolScope::default()
                .check("write", &json!({"path":"file"}), cwd, cwd)
                .is_ok()
        );
    }
}
