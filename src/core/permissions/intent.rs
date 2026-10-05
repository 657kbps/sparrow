//! Turning a tool call into the ordered gate decisions the service runs.
//!
//! Mirrors pi-permission-system's `src/handlers/gates/tool-call-gate-pipeline.ts`
//! and the input normalizers of `src/access-intent/`: the cross-cutting `path`
//! gate, the
//! `external_directory` boundary gate, the two bash gates, and the per-tool
//! surface gate, in that order.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::Value;

use super::bash::{BashProgram, resolve_command_check};
use super::normalize;
use super::path::{AccessPath, canonical, outside_working_directory};
use super::rule::{
    Check, Rule, Ruleset, State, evaluate_any_value, most_restrictive, order_deny_first,
};
use super::surfaces::{family_members, surface_for_effect, surface_for_tool};

/// A composed policy: the synthesized default, the config rules, and whatever
/// session approvals the current session has recorded.
#[derive(Clone, Debug)]
pub struct Policy {
    rules: Ruleset,
    session: Ruleset,
    cwd: PathBuf,
    canonical_cwd: PathBuf,
    home: PathBuf,
    mcp_servers: Vec<String>,
}

impl Policy {
    /// Compose a policy from a permission document.
    pub fn new(
        permission: &Value,
        cwd: &Path,
        home: &Path,
        mcp_servers: Vec<String>,
    ) -> Result<Self> {
        let rules = normalize::compose(
            normalize::universal_fallback(permission),
            normalize::rules_from_config(permission)?,
        );
        Ok(Self {
            rules,
            session: Vec::new(),
            cwd: cwd.to_path_buf(),
            canonical_cwd: canonical(cwd).unwrap_or_else(|_| cwd.to_path_buf()),
            home: home.to_path_buf(),
            mcp_servers,
        })
    }

    /// Attach the session approvals recorded so far.
    pub fn with_session(mut self, session: Ruleset) -> Self {
        self.session = session;
        self
    }

    /// The rules a decision is evaluated against: defaults, config, then session.
    fn composed(&self) -> Cow<'_, Ruleset> {
        if self.session.is_empty() {
            Cow::Borrowed(&self.rules)
        } else {
            let mut rules = self.rules.clone();
            rules.extend(self.session.iter().cloned());
            Cow::Owned(rules)
        }
    }

    /// Evaluate one surface, folding a bare family over its directional members.
    pub fn resolve(&self, tool: &str, surface: &str, values: &[String]) -> Check {
        let rules = self.composed();
        if let Some((read, write)) = family_members(surface) {
            let first = self.resolve_surface(tool, &read, values, &rules);
            let second = self.resolve_surface(tool, &write, values, &rules);
            return most_restrictive([first, second]).expect("a family has two members");
        }
        self.resolve_surface(tool, surface, values, &rules)
    }

    fn resolve_surface(
        &self,
        tool: &str,
        surface: &str,
        values: &[String],
        rules: &[Rule],
    ) -> Check {
        let (rule, value) = evaluate_any_value(surface, values, rules, &self.home);
        Check::from_rule(tool, surface, &rule, Some(value))
    }

    /// The ordered gate decisions for one tool call.
    ///
    /// Every gate that applies produces a check, including an `allow`, because
    /// the caller compares consecutive evaluations to detect a target that
    /// changed while the call waited.
    pub fn gates(&self, tool: &str, args: &Value) -> Result<Vec<Check>> {
        let mut gates = Vec::new();
        let path = tool_path(tool, args);
        if tool == "bash" {
            let command = args["command"].as_str().context("Missing command")?;
            let program = BashProgram::parse(command, &self.cwd, &self.home)?;
            if let Some(check) = self.bash_external_directory_gate(&program) {
                gates.push(check);
            }
            if let Some(check) = self.bash_path_gate(&program) {
                gates.push(check);
            }
            let rules = self.composed();
            gates.push(resolve_command_check(&program, |command, spellings| {
                let values = bash_values(command, spellings);
                evaluate_any_value("bash", &values, &rules, &self.home).0
            }));
            return Ok(order_deny_first(gates));
        }

        if let Some(path) = path {
            let access = AccessPath::for_path(&path, &self.cwd, None, &self.home);
            if let Some(check) = self.path_gate(tool, &path, &access) {
                gates.push(check);
            }
            if let Some(check) = self.external_directory_gate(tool, &path, &access) {
                gates.push(check);
            }
            gates.push(self.resolve(tool, tool, access.values()));
        } else if tool == "mcp" {
            gates.push(self.resolve(tool, tool, &mcp_values(args, &self.mcp_servers)));
        } else {
            gates.push(self.resolve(tool, tool, &["*".to_string()]));
        }
        Ok(order_deny_first(gates))
    }

    /// The cross-cutting `path` gate for a tool's path argument.
    fn path_gate(&self, tool: &str, raw: &str, access: &AccessPath) -> Option<Check> {
        let surface = surface_for_tool("path", tool);
        let mut check = self.resolve(tool, &surface, access.values());
        if check.state == State::Allow {
            return None;
        }
        // Only the universal default fired: a config without a `path` key must
        // not start prompting at the path layer.
        check.pattern.as_ref()?;
        check.value = Some(raw.to_string());
        Some(check)
    }

    /// The `external_directory` boundary gate for a tool's path argument.
    fn external_directory_gate(&self, tool: &str, raw: &str, access: &AccessPath) -> Option<Check> {
        if access.boundary().is_empty()
            || !outside_working_directory(access.boundary(), &self.canonical_cwd)
        {
            return None;
        }
        let surface = surface_for_tool("external_directory", tool);
        let mut check = self.resolve(tool, &surface, access.values());
        check.value = Some(raw.to_string());
        Some(check)
    }

    /// The bash external-directory gate: only paths resolving outside the
    /// working directory, each on the narrowest surface its own effect names.
    fn bash_external_directory_gate(&self, program: &BashProgram) -> Option<Check> {
        let accesses = program.external_paths();
        if accesses.is_empty() {
            return None;
        }
        let uncovered: Vec<(Check, String)> = accesses
            .iter()
            .filter_map(|access| {
                let surface = surface_for_effect("external_directory", access.effect.effect);
                let check = self.resolve("bash", &surface, access.path.values());
                (check.state != State::Allow).then(|| (check, access.path.lexical().to_string()))
            })
            .collect();
        let worst = most_restrictive(uncovered.iter().map(|(check, _)| check.clone()))?;
        let value = uncovered
            .iter()
            .find(|(check, _)| check == &worst)
            .map(|(_, value)| value.clone());
        let mut worst = worst;
        worst.value = value;
        worst.command = Some(program.command().to_string());
        Some(worst)
    }

    /// The cross-cutting `path` gate for a bash command's path candidates.
    fn bash_path_gate(&self, program: &BashProgram) -> Option<Check> {
        let candidates = program.path_candidates();
        if candidates.is_empty() {
            return None;
        }
        let uncovered: Vec<(Check, String)> = candidates
            .iter()
            .filter_map(|candidate| {
                let surface = surface_for_effect("path", candidate.effect.effect);
                let check = self.resolve("bash", &surface, candidate.path.values());
                // No explicit path rule matched - only the universal default
                // fired - so the token is unrestricted.
                check.pattern.as_ref()?;
                (check.state != State::Allow).then(|| (check, candidate.token.clone()))
            })
            .collect();
        let worst = most_restrictive(uncovered.iter().map(|(check, _)| check.clone()))?;
        let value = uncovered
            .iter()
            .find(|(check, _)| check == &worst)
            .map(|(_, value)| value.clone());
        let mut worst = worst;
        worst.value = value;
        worst.command = Some(program.command().to_string());
        Some(worst)
    }

    /// The session rule an approval records, so the next similar call is a hit.
    pub fn session_rule(&self, check: &Check) -> Rule {
        if check.request_only || check.pattern.is_none() {
            return Rule::session(&check.surface, check.approval_value());
        }
        Rule::session(&check.surface, check.pattern.clone().unwrap_or_default())
    }
}

/// The path a tool call accesses, for the cross-cutting gates.
fn tool_path(tool: &str, args: &Value) -> Option<String> {
    let path = if tool == "mcp" {
        args["args"]["path"].as_str()
    } else {
        args["path"].as_str()
    };
    path.filter(|path| !path.trim().is_empty())
        .map(String::from)
}

/// Strip leading shell comment lines so pattern matching operates on the
/// command rather than on a `# description` prefix.
pub fn strip_bash_comment_lines(command: &str) -> String {
    let lines: Vec<&str> = command.lines().collect();
    let start = lines
        .iter()
        .position(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
        .unwrap_or(lines.len());
    lines[start..].join("\n")
}

/// The `bash` surface's lookup values: the command, then any other spellings.
fn bash_values(command: &str, spellings: &[String]) -> Vec<String> {
    let stripped = strip_bash_comment_lines(command);
    let match_value = if stripped.is_empty() {
        command.to_string()
    } else {
        stripped
    };
    let mut values = vec![match_value];
    for spelling in spellings {
        if !values.contains(spelling) {
            values.push(spelling.clone());
        }
    }
    values
}

/// The `mcp` surface's lookup values: the derived targets, then the
/// surface-wide `mcp` name, so a rule on either spelling reaches the same call.
fn mcp_values(input: &Value, servers: &[String]) -> Vec<String> {
    let mut values = mcp_targets(input, servers);
    if !values.iter().any(|value| value == "mcp") {
        values.push("mcp".to_string());
    }
    values
}

/// The `mcp` surface's ordered lookup candidates, most specific first.
fn mcp_targets(input: &Value, servers: &[String]) -> Vec<String> {
    let mut targets = TargetList::default();
    let tool = non_empty(input["tool"].as_str());
    let server = non_empty(input["server"].as_str());
    let connect = non_empty(input["connect"].as_str());
    let describe = non_empty(input["describe"].as_str());
    let search = non_empty(input["search"].as_str());

    if let Some(tool) = tool {
        push_mcp_tool_targets(tool, server, servers, &mut targets);
        targets.add("mcp_call");
    } else if let Some(connect) = connect {
        targets.add(&format!("mcp_connect_{connect}"));
        targets.add(connect);
        targets.add("mcp_connect");
    } else if let Some(describe) = describe {
        push_mcp_tool_targets(describe, server, servers, &mut targets);
        targets.add("mcp_describe");
    } else if let Some(search) = search {
        if let Some(server) = server {
            targets.add(&format!("mcp_server_{server}"));
            targets.add(server);
        }
        targets.add(search);
        targets.add("mcp_search");
    } else if let Some(server) = server {
        targets.add(&format!("mcp_server_{server}"));
        targets.add(server);
        targets.add("mcp_list");
    } else {
        targets.add("mcp_status");
    }
    targets.items
}

fn push_mcp_tool_targets(
    reference: &str,
    server_hint: Option<&str>,
    servers: &[String],
    targets: &mut TargetList,
) {
    let qualified = reference.split_once(':').and_then(|(server, tool)| {
        let (server, tool) = (server.trim(), tool.trim());
        (!server.is_empty() && !tool.is_empty()).then_some((server, tool))
    });
    let server = server_hint.or(qualified.map(|(server, _)| server));
    let tool = qualified.map(|(_, tool)| tool).unwrap_or(reference);

    if let Some(server) = server {
        if tool.starts_with(&format!("{server}_")) {
            targets.add(tool);
        } else {
            targets.add(&format!("{server}_{tool}"));
            targets.add(&format!("{server}:{tool}"));
        }
        targets.add(server);
    } else if let Some(prefix) = longest_prefix_server(tool, servers) {
        targets.add(tool);
        targets.add(&prefix);
    } else {
        for name in servers {
            if tool.ends_with(&format!("_{name}")) {
                targets.add(&format!("{name}_{tool}"));
                targets.add(&format!("{name}:{tool}"));
                targets.add(name);
            }
        }
    }
    targets.add(tool);
    targets.add(reference);
}

/// The longest configured server name that prefixes `tool_name`.
fn longest_prefix_server(tool_name: &str, servers: &[String]) -> Option<String> {
    servers
        .iter()
        .map(|server| server.trim())
        .filter(|server| !server.is_empty() && tool_name.starts_with(&format!("{server}_")))
        .max_by_key(|server| server.len())
        .map(String::from)
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.filter(|value| !value.trim().is_empty())
}

/// An ordered accumulator that owns the uniqueness invariant.
#[derive(Default)]
struct TargetList {
    items: Vec<String>,
}

impl TargetList {
    fn add(&mut self, value: &str) {
        if value.is_empty() || self.items.iter().any(|item| item == value) {
            return;
        }
        self.items.push(value.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn policy(permission: Value, cwd: &Path) -> Policy {
        Policy::new(
            &permission,
            cwd,
            Path::new("/home/test"),
            vec!["exa".into()],
        )
        .unwrap()
    }

    #[test]
    fn a_config_without_a_path_key_never_prompts_at_the_path_layer() {
        let root = tempfile::tempdir().unwrap();
        let policy = policy(json!({"*": "ask"}), root.path());
        let gates = policy
            .gates("write", &json!({"path": "created.txt"}))
            .unwrap();
        assert_eq!(gates.len(), 1);
        assert_eq!(gates[0].surface, "write");
        assert_eq!(gates[0].state, State::Ask);
        // No explicit path rule matched, so only the per-tool gate applies.
        assert!(gates.iter().all(|gate| gate.surface == "write"));
    }

    #[test]
    fn directional_path_rules_apply_per_direction() {
        let root = tempfile::tempdir().unwrap();
        let policy = policy(
            json!({"*": "allow", "path_read": {"*.env": "deny"}, "path_write": {"*.env": "ask"}}),
            root.path(),
        );
        let read = policy.gates("read", &json!({"path": ".env"})).unwrap();
        assert!(read.iter().any(|gate| gate.state == State::Deny));
        let write = policy.gates("write", &json!({"path": "src/.env"})).unwrap();
        assert!(write.iter().any(|gate| gate.state == State::Ask));
        assert!(write.iter().all(|gate| gate.state != State::Deny));
    }

    #[test]
    fn edit_folds_both_directions_of_the_bare_family() {
        let root = tempfile::tempdir().unwrap();
        let policy = policy(
            json!({"*": "allow", "path_write": {"*.env": "deny"}}),
            root.path(),
        );
        let gates = policy.gates("edit", &json!({"path": ".env"})).unwrap();
        assert!(gates.iter().any(|gate| gate.state == State::Deny));
    }

    #[test]
    fn external_paths_prompt_only_outside_the_working_directory() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let policy = policy(
            json!({"*": "allow", "external_directory": "ask"}),
            root.path(),
        );
        assert!(
            policy
                .gates("read", &json!({"path": "inside.txt"}))
                .unwrap()
                .iter()
                .all(|gate| gate.state == State::Allow)
        );
        let outside_path = outside.path().join("note.txt");
        let gates = policy
            .gates("read", &json!({"path": outside_path.to_string_lossy()}))
            .unwrap();
        assert!(
            gates
                .iter()
                .any(|gate| gate.surface == "external_directory_read")
        );
    }

    #[test]
    fn bash_gates_report_the_command_and_its_units() {
        let root = tempfile::tempdir().unwrap();
        let policy = policy(
            json!({"*": "allow", "bash": {"*": "allow", "rm *": "deny"}}),
            root.path(),
        );
        let gates = policy
            .gates("bash", &json!({"command": "cd . && rm -rf x"}))
            .unwrap();
        assert_eq!(gates[0].state, State::Deny);
        assert_eq!(gates[0].pattern.as_deref(), Some("rm *"));
    }

    #[test]
    fn mcp_targets_derive_from_the_input_shape() {
        let targets = mcp_targets(&json!({"tool": "github:search"}), &["github".into()]);
        assert_eq!(
            targets,
            vec![
                "github_search",
                "github:search",
                "github",
                "search",
                "mcp_call"
            ]
        );
        assert_eq!(
            mcp_targets(&json!({"connect": "exa"}), &[]),
            vec!["mcp_connect_exa", "exa", "mcp_connect"]
        );
        assert_eq!(mcp_targets(&json!({}), &[]), vec!["mcp_status"]);
    }

    #[test]
    fn session_rules_are_appended_after_config_rules() {
        let root = tempfile::tempdir().unwrap();
        let policy = policy(
            json!({"*": "allow", "bash": {"printf *": "ask"}}),
            root.path(),
        )
        .with_session(vec![Rule::session("bash", "printf *")]);
        let gates = policy
            .gates("bash", &json!({"command": "printf a > out.txt"}))
            .unwrap();
        assert!(gates.iter().all(|gate| gate.state == State::Allow));
    }
}
