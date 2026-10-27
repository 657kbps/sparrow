//! Turning a tool call into the ordered gate decisions the service runs.
//!
//! Tool inputs project onto cross-cutting `path` and `external`
//! gates, bash command/path gates, and per-tool surface gates. Denials are
//! ordered first before the service asks for any approvals.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::Value;

use super::bash::{BashProgram, resolve_command_check};
use super::normalize;
use super::path::{AccessPath, canonical, inside, outside_working_directory};
use super::pwsh::{PwshProgram, pwsh_values, resolve_pwsh_command_check};
use super::rule::{
    Check, Rule, Ruleset, State, evaluate_any_value, evaluate_path, is_path_surface,
    most_restrictive, order_deny_first,
};
use super::surfaces::{family_members, is_read_surface, surface_for_effect, surface_for_tool};

/// A composed policy: the synthesized default, the config rules, and whatever
/// session approvals the current session has recorded.
#[derive(Clone, Debug)]
pub struct Policy {
    rules: Ruleset,
    session: Ruleset,
    cwd: PathBuf,
    canonical_cwd: PathBuf,
    canonical_skills: PathBuf,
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
        let skills = crate::core::skills::user_root(home);
        let rules = normalize::compose(
            normalize::universal_fallback(permission),
            normalize::rules_from_config(permission)?,
        );
        Ok(Self {
            rules,
            session: Vec::new(),
            cwd: cwd.to_path_buf(),
            canonical_cwd: canonical(cwd).unwrap_or_else(|_| cwd.to_path_buf()),
            canonical_skills: canonical(&skills).unwrap_or(skills),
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
    pub fn resolve(
        &self,
        tool: &str,
        surface: &str,
        values: &[String],
        access: Option<&AccessPath>,
    ) -> Check {
        let rules = self.composed();
        // An unproven shell effect folds over both directions, but does not
        // prove that a missing path is a file (for example, mkdir's target).
        let file_only = matches!(tool, "read" | "write" | "edit")
            || (tool == "bash" && surface.ends_with("_write"));
        if let Some((read, write)) = family_members(surface) {
            let first = self.resolve_surface(tool, &read, values, &rules, access, file_only);
            let second = self.resolve_surface(tool, &write, values, &rules, access, file_only);
            return most_restrictive([first, second]).expect("a family has two members");
        }
        self.resolve_surface(tool, surface, values, &rules, access, file_only)
    }

    fn resolve_surface(
        &self,
        tool: &str,
        surface: &str,
        values: &[String],
        rules: &[Rule],
        access: Option<&AccessPath>,
        file_only: bool,
    ) -> Check {
        let (rule, value) = if let Some(access) = access {
            evaluate_path(surface, access, rules, &self.cwd, &self.home, file_only)
        } else {
            evaluate_any_value(surface, values, rules, &self.home, false)
        };
        let mut check = Check::from_rule(tool, surface, &rule, Some(value));
        if is_path_surface(surface)
            && let Some(access) = access
        {
            let path = if access.boundary().is_empty() {
                access.lexical()
            } else {
                access.boundary()
            };
            if Path::new(path).is_absolute() {
                check.approval_path = Some(path.to_string());
            }
        }
        check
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
            if let Some(check) = self.bash_external_gate(&program) {
                gates.push(check);
            }
            if let Some(check) = self.bash_path_gate(&program) {
                gates.push(check);
            }
            let rules = self.composed();
            gates.push(resolve_command_check(&program, |command, spellings| {
                let values = bash_values(command, spellings);
                evaluate_any_value("bash", &values, &rules, &self.home, false).0
            }));
            return Ok(order_deny_first(gates));
        }

        if tool == "pwsh" {
            let command = args["command"].as_str().context("Missing command")?;
            let program = PwshProgram::parse(command)?;
            let rules = self.composed();
            gates.push(resolve_pwsh_command_check(
                &program,
                |command, spellings| {
                    let values = pwsh_values(command, spellings);
                    evaluate_any_value("pwsh", &values, &rules, &self.home, false).0
                },
            ));
            return Ok(order_deny_first(gates));
        }

        if let Some(path) = path {
            let access = AccessPath::for_path(&path, &self.cwd, None, &self.home);
            if let Some(check) = self.path_gate(tool, &path, &access) {
                gates.push(check);
            }
            if let Some(check) = self.external_gate(tool, &path, &access) {
                gates.push(check);
            }
            let mut check = self.resolve(tool, tool, access.values(), Some(&access));
            // The skills default trusts the actual target, not a lexical alias.
            // Explicit config and session rules keep their normal precedence.
            if tool == "read"
                && check.pattern.is_none()
                && inside(access.boundary(), &self.canonical_skills)
            {
                check.state = State::Allow;
            }
            gates.push(check);
        } else if tool == "mcp" {
            gates.push(self.resolve(tool, tool, &mcp_values(args, &self.mcp_servers), None));
        } else {
            gates.push(self.resolve(tool, tool, &["*".to_string()], None));
        }
        Ok(order_deny_first(gates))
    }

    /// The cross-cutting `path` gate for a tool's path argument.
    fn path_gate(&self, tool: &str, raw: &str, access: &AccessPath) -> Option<Check> {
        let surface = surface_for_tool("path", tool);
        let mut check = self.resolve(tool, &surface, access.values(), Some(access));
        if check.state == State::Allow {
            return None;
        }
        // Only the universal default fired: a config without a `path` key must
        // not start prompting at the path layer.
        check.pattern.as_ref()?;
        check.value = Some(raw.to_string());
        Some(check)
    }

    /// The `external` boundary gate for a tool's path argument.
    fn external_gate(&self, tool: &str, raw: &str, access: &AccessPath) -> Option<Check> {
        if access.boundary().is_empty()
            || !outside_working_directory(access.boundary(), &self.canonical_cwd)
        {
            return None;
        }
        let surface = surface_for_tool("external", tool);
        // The user skills directory holds the instructions the product itself
        // tells the model to load: a proven read of it is not external access.
        if self.user_skill_read(&surface, access.boundary()) {
            return None;
        }
        let mut check = self.resolve(tool, &surface, access.values(), Some(access));
        check.value = Some(raw.to_string());
        Some(check)
    }

    /// Whether a proven read reaches the user skills directory.
    fn user_skill_read(&self, surface: &str, boundary: &str) -> bool {
        is_read_surface(surface) && inside(boundary, &self.canonical_skills)
    }

    /// The bash external gate: only paths resolving outside the
    /// working directory, each on the narrowest surface its own effect names.
    fn bash_external_gate(&self, program: &BashProgram) -> Option<Check> {
        let accesses = program.external_paths();
        if accesses.is_empty() {
            return None;
        }
        let uncovered: Vec<(Check, String)> = accesses
            .iter()
            .filter_map(|access| {
                let surface = surface_for_effect("external", access.effect.effect);
                if self.user_skill_read(&surface, access.path.boundary()) {
                    return None;
                }
                let check =
                    self.resolve("bash", &surface, access.path.values(), Some(&access.path));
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
                let check = self.resolve(
                    "bash",
                    &surface,
                    candidate.path.values(),
                    Some(&candidate.path),
                );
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
        let exact = check.request_only
            || check
                .pattern
                .as_ref()
                .is_none_or(|pattern| !pattern.contains(['*', '?']));
        if is_path_surface(&check.surface)
            && exact
            && let Some(path) = &check.approval_path
        {
            // Every exact path approval (including universal/default asks and
            // literal FILE rules) binds the resolved target and its type. Do
            // not accidentally grant directory discovery after file replacement.
            return Rule::session_path(&check.surface, path);
        }
        if check.request_only || check.pattern.is_none() {
            if check.surface.eq_ignore_ascii_case("pwsh") {
                return Rule::session_pwsh_command(check.approval_value());
            }
            return Rule::session(&check.surface, check.approval_value());
        }
        Rule::session(&check.surface, check.pattern.as_deref().unwrap_or_default())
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

    struct SkillsFixture {
        _home: tempfile::TempDir,
        _cwd: tempfile::TempDir,
        skill: PathBuf,
        policy: Policy,
    }

    /// A policy whose home holds a user skill while the working directory is a
    /// project elsewhere, so every skill read crosses the boundary.
    fn skills_fixture(permission: Value) -> SkillsFixture {
        let home = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let skill = home
            .path()
            .join(".config/sparrow/skills/today-date/SKILL.md");
        std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
        std::fs::write(&skill, "# today").unwrap();
        let policy = Policy::new(&permission, cwd.path(), home.path(), Vec::new()).unwrap();
        SkillsFixture {
            _home: home,
            _cwd: cwd,
            skill,
            policy,
        }
    }

    #[test]
    fn reading_the_user_skills_directory_is_allowed_by_default() {
        let fixture = skills_fixture(json!({"*": "ask"}));
        let root = fixture.skill.parent().unwrap().parent().unwrap();
        #[cfg(unix)]
        let alias = fixture._cwd.path().join("skill-link.md");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&fixture.skill, &alias).unwrap();
        let paths = [fixture.skill.as_path(), root].into_iter();
        #[cfg(unix)]
        let paths = paths.chain(std::iter::once(alias.as_path()));
        for path in paths {
            let gates = fixture
                .policy
                .gates("read", &json!({"path": path.to_string_lossy()}))
                .unwrap();
            assert!(
                gates.iter().all(|gate| gate.state == State::Allow),
                "{gates:?}"
            );
        }
    }

    #[test]
    fn files_outside_the_user_skills_root_keep_the_read_fallback() {
        let fixture = skills_fixture(json!({"*": "ask"}));
        for relative in ["notes.md", ".config/sparrow/skills-other/SKILL.md"] {
            let path = fixture._home.path().join(relative);
            let gates = fixture
                .policy
                .gates("read", &json!({"path": path.to_string_lossy()}))
                .unwrap();
            assert!(
                gates
                    .iter()
                    .any(|gate| gate.surface == "read" && gate.state == State::Ask),
                "{gates:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_user_skills_root_is_still_readable_by_default() {
        let home = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let backing = tempfile::tempdir().unwrap();
        let root = crate::core::skills::user_root(home.path());
        std::fs::create_dir_all(root.parent().unwrap()).unwrap();
        std::fs::write(backing.path().join("SKILL.md"), "# instructions").unwrap();
        std::os::unix::fs::symlink(backing.path(), &root).unwrap();
        let policy =
            Policy::new(&json!({"*": "ask"}), cwd.path(), home.path(), Vec::new()).unwrap();
        for path in [root.join("SKILL.md"), backing.path().join("SKILL.md")] {
            let gates = policy
                .gates("read", &json!({"path": path.to_string_lossy()}))
                .unwrap();
            assert!(
                gates.iter().all(|gate| gate.state == State::Allow),
                "{gates:?}"
            );
        }
    }

    #[test]
    fn user_skills_reads_never_cross_the_external_boundary() {
        let fixture = skills_fixture(json!({"*": "allow", "external": "ask"}));
        let gates = fixture
            .policy
            .gates("read", &json!({"path": fixture.skill.to_string_lossy()}))
            .unwrap();
        assert!(
            gates.iter().all(|gate| gate.state == State::Allow),
            "{gates:?}"
        );
        // An unrelated external file still crosses it.
        let outside = tempfile::tempdir().unwrap();
        let note = outside.path().join("note.txt");
        std::fs::write(&note, "x").unwrap();
        let gates = fixture
            .policy
            .gates("read", &json!({"path": note.to_string_lossy()}))
            .unwrap();
        assert!(
            gates.iter().any(|gate| gate.surface == "external_read"),
            "{gates:?}"
        );
    }

    #[test]
    fn config_rules_still_win_over_the_user_skills_default() {
        let fixture = skills_fixture(json!(
            {"*": "allow", "read": {"~/.config/sparrow/skills/*": "deny"}}
        ));
        let gates = fixture
            .policy
            .gates("read", &json!({"path": fixture.skill.to_string_lossy()}))
            .unwrap();
        assert!(
            gates.iter().any(|gate| gate.state == State::Deny),
            "{gates:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn explicit_read_rules_and_session_approvals_still_match_symlink_aliases() {
        let fixture = skills_fixture(json!({
            "*": "ask",
            "read": {"~/.config/sparrow/skills/*": "deny"}
        }));
        let alias = fixture._cwd.path().join("skill-link.md");
        std::os::unix::fs::symlink(&fixture.skill, &alias).unwrap();
        let args = json!({"path": alias.to_string_lossy()});
        let gates = fixture.policy.gates("read", &args).unwrap();
        assert_eq!(gates.len(), 1, "{gates:?}");
        assert_eq!(gates[0].state, State::Deny);
        assert_eq!(
            gates[0].pattern.as_deref(),
            Some("~/.config/sparrow/skills/*")
        );

        let policy = fixture
            .policy
            .with_session(vec![Rule::session("read", alias.to_string_lossy())]);
        let gates = policy.gates("read", &args).unwrap();
        assert_eq!(gates.len(), 1, "{gates:?}");
        assert_eq!(gates[0].state, State::Allow);
        assert_eq!(gates[0].pattern.as_deref(), alias.to_str());
    }

    #[test]
    fn writing_to_the_user_skills_directory_still_crosses_the_boundary() {
        let fixture = skills_fixture(json!({"*": "allow", "external": "ask"}));
        let gates = fixture
            .policy
            .gates("write", &json!({"path": fixture.skill.to_string_lossy()}))
            .unwrap();
        assert!(
            gates
                .iter()
                .any(|gate| gate.surface == "external_write" && gate.state == State::Ask),
            "{gates:?}"
        );
    }

    #[test]
    fn bash_reads_of_the_user_skills_directory_stay_inside_the_boundary() {
        let fixture = skills_fixture(json!(
            {"*": "allow", "external": "ask", "bash": "allow"}
        ));
        let command = format!("cat {}", fixture.skill.display());
        let gates = fixture
            .policy
            .gates("bash", &json!({"command": command}))
            .unwrap();
        assert!(
            gates.iter().all(|gate| gate.state == State::Allow),
            "{gates:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn user_skills_symlinks_cannot_smuggle_external_reads() {
        let fixture = skills_fixture(json!({"*": "allow", "external": "ask"}));
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.txt");
        std::fs::write(&secret, "private").unwrap();
        let link = fixture.skill.parent().unwrap().join("secret-link.txt");
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        let gates = fixture
            .policy
            .gates("read", &json!({"path": link.to_string_lossy()}))
            .unwrap();
        assert!(
            gates.iter().any(|gate| gate.surface == "external_read"),
            "{gates:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn user_skills_symlinks_into_cwd_do_not_bypass_read_approval() {
        let fixture = skills_fixture(json!({"*": "ask"}));
        let secret = fixture._cwd.path().join("secret.txt");
        std::fs::write(&secret, "private").unwrap();
        let link = fixture.skill.parent().unwrap().join("secret-link.txt");
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        for path in [&secret, &link] {
            let gates = fixture
                .policy
                .gates("read", &json!({"path": path.to_string_lossy()}))
                .unwrap();
            assert_eq!(gates.len(), 1, "{gates:?}");
            assert_eq!(gates[0].surface, "read");
            assert_eq!(gates[0].state, State::Ask, "{gates:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn user_skills_symlinks_do_not_bypass_reads_when_external_access_is_allowed() {
        let fixture = skills_fixture(json!({"*": "ask", "external": "allow"}));
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.txt");
        std::fs::write(&secret, "private").unwrap();
        let link = fixture.skill.parent().unwrap().join("secret-link.txt");
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        let gates = fixture
            .policy
            .gates("read", &json!({"path": link.to_string_lossy()}))
            .unwrap();
        assert!(
            gates
                .iter()
                .any(|gate| gate.surface == "read" && gate.state == State::Ask),
            "{gates:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn unresolved_user_skills_symlinks_do_not_inherit_the_read_default() {
        let fixture = skills_fixture(json!({"*": "ask"}));
        let link = fixture.skill.parent().unwrap().join("loop.txt");
        std::os::unix::fs::symlink(&link, &link).unwrap();
        let gates = fixture
            .policy
            .gates("read", &json!({"path": link.to_string_lossy()}))
            .unwrap();
        assert_eq!(gates.len(), 1, "{gates:?}");
        assert_eq!(gates[0].surface, "read");
        assert_eq!(gates[0].state, State::Ask);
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
        let policy = policy(json!({"*": "allow", "external": "ask"}), root.path());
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
        assert!(gates.iter().any(|gate| gate.surface == "external_read"));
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
    fn path_wildcard_allow_allows_reading_directory_root_via_gates() {
        let root = tempfile::tempdir().unwrap();
        let sub = root.path().join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let p = policy(
            json!({
                "*": "ask",
                "read": {
                    "sub/*": "allow"
                }
            }),
            root.path(),
        );

        // Reading sub directory directly is allowed
        let gates = p.gates("read", &json!({"path": "sub"})).unwrap();
        assert!(
            gates.iter().all(|gate| gate.state == State::Allow),
            "expected Allow for reading directory root, got: {gates:?}"
        );

        // Sibling directory remains Ask
        let sibling = root.path().join("sub-sibling");
        std::fs::create_dir_all(&sibling).unwrap();
        let sibling_gates = p.gates("read", &json!({"path": "sub-sibling"})).unwrap();
        assert!(
            sibling_gates.iter().any(|gate| gate.state == State::Ask),
            "expected Ask for sibling directory, got: {sibling_gates:?}"
        );
    }

    #[test]
    fn directory_root_read_grants_require_an_existing_directory() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().join("workspace");
        let src = root.path().join("src");
        let directory = src.join("child");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&directory).unwrap();
        let secret = src.join(".env");
        let notes = root.path().join("notes");
        let missing = root.path().join("missing");
        std::fs::write(&secret, "secret").unwrap();
        std::fs::write(&notes, "notes").unwrap();

        for surface in ["read", "path_read", "external_read"] {
            let p = policy(
                json!({
                    "*": "allow",
                    (surface): {
                        "*": "ask",
                        (format!("{}/*/*", src.display())): "allow",
                        (format!("{}/*", notes.display())): "allow",
                        (format!("{}/*", missing.display())): "allow"
                    }
                }),
                &cwd,
            );
            for target in [&secret, &notes, &missing] {
                let gates = p.gates("read", &json!({"path": target})).unwrap();
                assert!(
                    gates
                        .iter()
                        .any(|gate| gate.surface == surface && gate.state == State::Ask),
                    "{surface} must not grant a non-directory root {target:?}: {gates:?}"
                );
                if surface != "read" {
                    let gates = p
                        .gates(
                            "bash",
                            &json!({"command": format!("cat '{}'", target.display())}),
                        )
                        .unwrap();
                    assert!(
                        gates
                            .iter()
                            .any(|gate| gate.surface == surface && gate.state == State::Ask),
                        "bash {surface} must not grant a non-directory root {target:?}: {gates:?}"
                    );
                }
            }
            let gates = p.gates("read", &json!({"path": directory})).unwrap();
            assert!(
                gates.iter().all(|gate| gate.state == State::Allow),
                "{surface} should still allow the directory root: {gates:?}"
            );
            if surface != "read" {
                let gates = p
                    .gates(
                        "bash",
                        &json!({"command": format!("cat '{}'", directory.display())}),
                    )
                    .unwrap();
                assert!(
                    gates.iter().all(|gate| gate.state == State::Allow),
                    "bash {surface} should still allow the directory root: {gates:?}"
                );
            }
        }
    }

    #[test]
    fn directory_root_read_grants_recheck_target_type() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("sub");
        std::fs::create_dir(&target).unwrap();
        let p = policy(json!({"*": "ask", "read": {"sub/*": "allow"}}), root.path());
        let args = json!({"path": "sub"});
        assert!(
            p.gates("read", &args)
                .unwrap()
                .iter()
                .all(|gate| gate.state == State::Allow)
        );

        std::fs::remove_dir(&target).unwrap();
        std::fs::write(&target, "now a file").unwrap();
        assert!(
            p.gates("read", &args)
                .unwrap()
                .iter()
                .any(|gate| gate.state == State::Ask)
        );
    }

    #[cfg(unix)]
    #[test]
    fn directory_root_read_grants_follow_symlink_target_type() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("directory");
        let file = root.path().join("file");
        std::fs::create_dir(&directory).unwrap();
        std::fs::write(&file, "content").unwrap();
        std::os::unix::fs::symlink(&directory, root.path().join("dir-link")).unwrap();
        std::os::unix::fs::symlink(&file, root.path().join("file-link")).unwrap();
        std::os::unix::fs::symlink(root.path().join("missing"), root.path().join("broken-link"))
            .unwrap();
        let p = policy(
            json!({"*": "ask", "read": {"dir-link/*": "allow", "file-link/*": "allow", "broken-link/*": "allow"}}),
            root.path(),
        );
        let gates = p.gates("read", &json!({"path": "dir-link"})).unwrap();
        assert!(
            gates.iter().all(|gate| gate.state == State::Allow),
            "{gates:?}"
        );
        for path in ["file-link", "broken-link"] {
            let gates = p.gates("read", &json!({"path": path})).unwrap();
            assert!(
                gates.iter().any(|gate| gate.state == State::Ask),
                "{path}: {gates:?}"
            );
        }
    }

    #[test]
    fn directory_root_write_grants_require_existing_directories_via_gates() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().join("workspace");
        let directory = root.path().join("notes");
        let sibling = root.path().join("notes-private");
        let file = root.path().join("file");
        let missing = root.path().join("missing");
        std::fs::create_dir(&cwd).unwrap();
        std::fs::create_dir(&directory).unwrap();
        std::fs::create_dir(&sibling).unwrap();
        std::fs::write(&file, "content").unwrap();

        for (tool, surface) in [
            ("write", "write"),
            ("edit", "edit"),
            ("write", "path_write"),
            ("edit", "path_write"),
            ("write", "external_write"),
            ("edit", "external_write"),
        ] {
            let p = policy(
                json!({
                    "*": "allow",
                    (surface): {
                        "*": "ask",
                        (format!("{}/*", directory.display())): "allow",
                        (format!("{}/*", file.display())): "allow",
                        (format!("{}/*", missing.display())): "allow"
                    }
                }),
                &cwd,
            );
            for target in [&directory, &directory.join("new-file")] {
                let gates = p.gates(tool, &json!({"path": target})).unwrap();
                assert!(
                    gates.iter().all(|gate| gate.state == State::Allow),
                    "{tool} {surface} should allow {target:?}: {gates:?}"
                );
            }
            for target in [&sibling, &file, &missing] {
                let gates = p.gates(tool, &json!({"path": target})).unwrap();
                assert!(
                    gates
                        .iter()
                        .any(|gate| gate.surface == surface && gate.state == State::Ask),
                    "{tool} {surface} must not grant {target:?}: {gates:?}"
                );
            }

            if surface.ends_with("_write") {
                // Analyze only: mkdir's unproven effect checks both directions.
                for target in [&directory, &sibling, &file, &missing] {
                    let gates = p
                        .gates(
                            "bash",
                            &json!({"command": format!("mkdir -p '{}'", target.display())}),
                        )
                        .unwrap();
                    if target == &directory {
                        assert!(
                            gates.iter().all(|gate| gate.state == State::Allow),
                            "bash {surface} should allow {target:?}: {gates:?}"
                        );
                    } else {
                        assert!(
                            gates.iter().any(|gate| gate.state == State::Ask),
                            "bash {surface} must not grant {target:?}: {gates:?}"
                        );
                    }
                }
            }

            // Type changes must invalidate the root grant without rebuilding the policy.
            std::fs::remove_dir(&directory).unwrap();
            std::fs::write(&directory, "now a file").unwrap();
            let gates = p.gates(tool, &json!({"path": directory})).unwrap();
            assert!(
                gates.iter().any(|gate| gate.state == State::Ask),
                "{tool} {surface} must recheck the directory type: {gates:?}"
            );
            std::fs::remove_file(&directory).unwrap();
            std::fs::create_dir(&directory).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn directory_root_write_grants_follow_symlink_target_type() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("directory");
        let file = root.path().join("file");
        std::fs::create_dir(&directory).unwrap();
        std::fs::write(&file, "content").unwrap();
        std::os::unix::fs::symlink(&directory, root.path().join("dir-link")).unwrap();
        std::os::unix::fs::symlink(&file, root.path().join("file-link")).unwrap();
        std::os::unix::fs::symlink(root.path().join("missing"), root.path().join("broken-link"))
            .unwrap();
        for (tool, surface) in [
            ("write", "write"),
            ("edit", "edit"),
            ("write", "path_write"),
            ("edit", "path_write"),
        ] {
            let p = policy(
                json!({"*": "allow", (surface): {
                    "*": "ask", "dir-link/*": "allow", "file-link/*": "allow", "broken-link/*": "allow"
                }}),
                root.path(),
            );
            let gates = p.gates(tool, &json!({"path": "dir-link"})).unwrap();
            assert!(
                gates.iter().all(|gate| gate.state == State::Allow),
                "{tool} {surface}: {gates:?}"
            );
            for path in ["file-link", "broken-link"] {
                let gates = p.gates(tool, &json!({"path": path})).unwrap();
                assert!(
                    gates.iter().any(|gate| gate.state == State::Ask),
                    "{tool} {surface} {path}: {gates:?}"
                );
            }
        }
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

    #[test]
    fn command_query_default_allows_queries_and_preserves_universal_deny() {
        let root = tempfile::tempdir().unwrap();

        // 1. Universal ask default allows command -v / -V queries without prompt.
        let default_ask_policy = policy(json!({"*": "ask"}), root.path());
        let allowed_queries = [
            "command -v cargo",
            "command -V cargo",
            "command -pv cargo",
            "command -p -v cargo",
            "command -v -p cargo",
            "command -v -- cargo",
        ];
        for cmd in allowed_queries {
            let gates = default_ask_policy
                .gates("bash", &json!({"command": cmd}))
                .unwrap();
            assert!(
                gates.iter().all(|gate| gate.state == State::Allow),
                "expected all allow for '{cmd}', got: {gates:?}"
            );
        }

        // Non-query command under universal ask still requires ask.
        let non_query_gates = default_ask_policy
            .gates("bash", &json!({"command": "cargo --version"}))
            .unwrap();
        assert!(
            non_query_gates.iter().any(|gate| gate.state == State::Ask),
            "expected ask for non-query command, got: {non_query_gates:?}"
        );

        // 2. Universal deny default is preserved for command queries.
        let default_deny_policy = policy(json!({"*": "deny"}), root.path());
        for cmd in ["command -v cargo", "command -V cargo"] {
            let gates = default_deny_policy
                .gates("bash", &json!({"command": cmd}))
                .unwrap();
            assert!(
                gates.iter().any(|gate| gate.state == State::Deny),
                "expected deny for '{cmd}' under universal deny, got: {gates:?}"
            );
        }
    }

    #[test]
    fn command_query_rm_allowed_but_chained_nested_and_process_sub_rm_denied() {
        let root = tempfile::tempdir().unwrap();
        let p = policy(
            json!({
                "*": "allow",
                "bash": {
                    "*": "allow",
                    "command -v *": "allow",
                    "rm *": "deny"
                }
            }),
            root.path(),
        );

        // Querying rm is allowed: target is not executed_unit and must not match rm *
        for cmd in ["command -v rm", "command -V rm", "command -v rm -rf"] {
            let gates = p.gates("bash", &json!({"command": cmd})).unwrap();
            assert!(
                gates.iter().all(|gate| gate.state == State::Allow),
                "expected allow for query '{cmd}', got: {gates:?}"
            );
        }

        // Chained rm, nested $(rm ...), and process substitution <(rm ...) remain denied by rm *
        let denied_cases = [
            ("command -v rm && rm -rf x", "chained rm via &&"),
            ("command -v rm; rm file", "chained rm via semicolon"),
            ("command -v $(rm -rf x)", "nested command substitution"),
            ("command -v <(rm -rf x)", "process substitution"),
        ];
        for (cmd, desc) in denied_cases {
            let gates = p.gates("bash", &json!({"command": cmd})).unwrap();
            assert_eq!(
                gates[0].state,
                State::Deny,
                "expected Deny for {desc} ('{cmd}'), got: {gates:?}"
            );
            assert_eq!(
                gates[0].pattern.as_deref(),
                Some("rm *"),
                "expected pattern 'rm *' for {desc}, got: {gates:?}"
            );
        }
    }

    #[test]
    fn command_query_explicit_ask_deny_and_session_rules_respected() {
        let root = tempfile::tempdir().unwrap();

        // Explicit config deny
        let deny_policy = policy(
            json!({
                "*": "allow",
                "bash": {
                    "*": "allow",
                    "command -v *": "deny"
                }
            }),
            root.path(),
        );
        let gates = deny_policy
            .gates("bash", &json!({"command": "command -v cargo"}))
            .unwrap();
        assert_eq!(gates[0].state, State::Deny);
        assert_eq!(gates[0].pattern.as_deref(), Some("command -v *"));

        // Explicit config ask (even under universal allow)
        let ask_policy = policy(
            json!({
                "*": "allow",
                "bash": {
                    "*": "allow",
                    "command -v *": "ask"
                }
            }),
            root.path(),
        );
        let gates = ask_policy
            .gates("bash", &json!({"command": "command -v cargo"}))
            .unwrap();
        assert_eq!(gates[0].state, State::Ask);
        assert_eq!(gates[0].pattern.as_deref(), Some("command -v *"));

        // Specific command patterns take precedence
        let specific_policy = policy(
            json!({
                "*": "ask",
                "bash": {
                    "command -v forbidden": "deny",
                    "command -v prompt_me": "ask"
                }
            }),
            root.path(),
        );
        let table = [
            (
                "command -v forbidden",
                State::Deny,
                Some("command -v forbidden"),
            ),
            (
                "command -v prompt_me",
                State::Ask,
                Some("command -v prompt_me"),
            ),
            ("command -v unmentioned", State::Allow, None),
        ];
        for (cmd, expected_state, expected_pattern) in table {
            let gates = specific_policy
                .gates("bash", &json!({"command": cmd}))
                .unwrap();
            assert_eq!(
                gates[0].state, expected_state,
                "unexpected state for '{cmd}': {gates:?}"
            );
            if let Some(pattern) = expected_pattern {
                assert_eq!(gates[0].pattern.as_deref(), Some(pattern));
            }
        }

        // Session approval overrides explicit config denial
        let session_policy =
            deny_policy.with_session(vec![Rule::session("bash", "command -v cargo")]);
        let gates = session_policy
            .gates("bash", &json!({"command": "command -v cargo"}))
            .unwrap();
        assert!(gates.iter().all(|gate| gate.state == State::Allow));

        let unapproved_gates = session_policy
            .gates("bash", &json!({"command": "command -v other"}))
            .unwrap();
        assert_eq!(unapproved_gates[0].state, State::Deny);
    }

    #[test]
    fn command_query_output_redirection_to_denied_path_still_denied() {
        let root = tempfile::tempdir().unwrap();
        let p = policy(
            json!({
                "*": "allow",
                "path_write": {
                    "protected.txt": "deny",
                    "*.secret": "deny"
                }
            }),
            root.path(),
        );

        // Output redirect writes to denied path -> blocked by path_write gate
        let blocked = [
            "command -v cargo > protected.txt",
            "command -v cargo > out.secret",
            "command -V cargo >> protected.txt",
        ];
        for cmd in blocked {
            let gates = p.gates("bash", &json!({"command": cmd})).unwrap();
            assert_eq!(
                gates[0].state,
                State::Deny,
                "expected Deny for '{cmd}', got: {gates:?}"
            );
            assert_eq!(
                gates[0].surface, "path_write",
                "expected path_write gate for '{cmd}', got: {gates:?}"
            );
        }

        // Output redirect to allowed path -> allowed
        let allowed_gates = p
            .gates(
                "bash",
                &json!({"command": "command -v cargo > allowed.txt"}),
            )
            .unwrap();
        assert!(
            allowed_gates.iter().all(|gate| gate.state == State::Allow),
            "expected allow for redirect to allowed.txt, got: {allowed_gates:?}"
        );
    }

    #[test]
    fn command_query_external_operand_read_only_and_redirect_write_blocked() {
        let cwd = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let outside_bin = outside.path().join("external_bin");
        let outside_out = outside.path().join("out.txt");
        std::fs::write(&outside_bin, "").unwrap();

        let p = policy(
            json!({
                "*": "allow",
                "external_read": "allow",
                "external_write": "deny"
            }),
            cwd.path(),
        );

        // 1. External operand query is read-only: allowed when read is allowed, even if write is denied
        let read_queries = [
            format!("command -v {}", outside_bin.display()),
            format!("command -V {}", outside_bin.display()),
        ];
        for cmd in &read_queries {
            let gates = p.gates("bash", &json!({"command": cmd})).unwrap();
            assert!(
                gates.iter().all(|gate| gate.state == State::Allow),
                "expected allow for read-only external query '{cmd}', got: {gates:?}"
            );
        }

        // 2. Output redirection to external file proves write -> blocked by external_write
        let write_redirects = [
            format!("command -v cargo > {}", outside_out.display()),
            format!(
                "command -v {} > {}",
                outside_bin.display(),
                outside_out.display()
            ),
        ];
        for cmd in &write_redirects {
            let gates = p.gates("bash", &json!({"command": cmd})).unwrap();
            assert_eq!(
                gates[0].state,
                State::Deny,
                "expected Deny for external write redirect '{cmd}', got: {gates:?}"
            );
            assert_eq!(
                gates[0].surface, "external_write",
                "expected external_write gate for '{cmd}', got: {gates:?}"
            );
        }

        // 3. Conversely, if external_read is denied, external operand query is blocked
        let strict_read_policy = policy(
            json!({
                "*": "allow",
                "external_read": "deny",
                "external_write": "allow"
            }),
            cwd.path(),
        );
        let gates = strict_read_policy
            .gates(
                "bash",
                &json!({"command": format!("command -v {}", outside_bin.display())}),
            )
            .unwrap();
        assert_eq!(gates[0].state, State::Deny);
        assert_eq!(gates[0].surface, "external_read");
    }

    #[test]
    fn ordinary_command_rm_and_command_terminator_remain_wrappers_not_query() {
        let root = tempfile::tempdir().unwrap();

        // 1. Under universal default ask: queries are allowed, but wrappers stay Ask
        let default_policy = policy(json!({"*": "ask"}), root.path());
        let query_gates = default_policy
            .gates("bash", &json!({"command": "command -v cargo"}))
            .unwrap();
        assert!(query_gates.iter().all(|gate| gate.state == State::Allow));

        for cmd in ["command rm file", "command -- -v file", "command tool -v"] {
            let gates = default_policy
                .gates("bash", &json!({"command": cmd}))
                .unwrap();
            assert_eq!(
                gates[0].state,
                State::Ask,
                "expected Ask for non-query wrapper '{cmd}', got: {gates:?}"
            );
        }

        // 2. Under explicit bash allow: wrappers without pure-reader floor exemption
        // floor to synthetic Ask (<indirection-bash-wrapper>)
        let allow_policy = policy(json!({"*": "allow", "bash": "allow"}), root.path());
        let query_gates = allow_policy
            .gates("bash", &json!({"command": "command -v cargo"}))
            .unwrap();
        assert!(query_gates.iter().all(|gate| gate.state == State::Allow));

        let wrapper_cases = [
            ("command rm file", Some("rm file")),
            ("command -- rm file", Some("rm file")),
            ("command -- -v file", None),
        ];
        for (cmd, expected_executed) in wrapper_cases {
            let gates = allow_policy
                .gates("bash", &json!({"command": cmd}))
                .unwrap();
            assert_eq!(
                gates[0].state,
                State::Ask,
                "expected floored Ask for '{cmd}', got: {gates:?}"
            );
            assert_eq!(
                gates[0].rule, "bash: <indirection-bash-wrapper>",
                "expected indirection wrapper sentinel for '{cmd}', got: {gates:?}"
            );
            assert_eq!(
                gates[0].executed_unit.as_deref(),
                expected_executed,
                "expected executed_unit '{expected_executed:?}' for '{cmd}', got: {gates:?}"
            );
        }

        // 3. Assets template permissions: explicit command -v * / -V * allow, rm * deny
        let template_policy = policy(
            json!({
                "*": "ask",
                "bash": {
                    "*": "ask",
                    "command -v *": "allow",
                    "command -V *": "allow",
                    "git status": "allow",
                    "rm *": "deny"
                }
            }),
            root.path(),
        );
        for cmd in [
            "command -v cargo",
            "command -V cargo",
            "command -v rm",
            "command -V rm",
        ] {
            let gates = template_policy
                .gates("bash", &json!({"command": cmd}))
                .unwrap();
            assert!(
                gates.iter().all(|gate| gate.state == State::Allow),
                "expected allow for query '{cmd}', got: {gates:?}"
            );
        }
        let rm_gates = template_policy
            .gates("bash", &json!({"command": "rm file"}))
            .unwrap();
        assert_eq!(rm_gates[0].state, State::Deny);
        assert_eq!(rm_gates[0].pattern.as_deref(), Some("rm *"));

        let command_rm_gates = template_policy
            .gates("bash", &json!({"command": "command rm file"}))
            .unwrap();
        assert_eq!(command_rm_gates[0].state, State::Ask);

        let command_terminator_gates = template_policy
            .gates("bash", &json!({"command": "command -- -v rm"}))
            .unwrap();
        assert_eq!(command_terminator_gates[0].state, State::Ask);
    }

    #[test]
    fn pwsh_template_permissions_safe_denied_floored_and_session_approvals() {
        let root = tempfile::tempdir().unwrap();
        let example: serde_json::Value =
            serde_json::from_str(include_str!("../../../tests/fixtures/config.json")).unwrap();
        let policy = crate::core::permissions::Policy::new(
            &example["permission"],
            root.path(),
            Path::new("/home/test"),
            Vec::new(),
        )
        .unwrap();

        // 1. Proven simple literal introspection commands are Allowed
        let simple_allows = [
            "Get-Command cargo",
            "get-command cargo",
            "gcm cargo",
            "Get-Location",
            "gl",
            "pwd",
            "git status",
            "Get-Location 2>$null",
            "gl *>$NULL; git status >$null",
            "Get-Command cargo | Get-Command git",
            "Get-ChildItem C:\\",
            "Get-ChildItem C:\\ 2>$null",
            "Get-ChildItem -Force | Select-Object Mode,Length,Name",
        ];
        for cmd in simple_allows {
            let gates = policy.gates("pwsh", &json!({"command": cmd})).unwrap();
            assert!(
                gates.iter().all(|gate| gate.state == State::Allow),
                "expected Allow for simple command '{cmd}', got: {gates:?}"
            );
        }

        // Without a PowerShell path analyzer, file reads and other execution
        // remain ask-by-default rather than bypassing path/external rules.
        for cmd in [
            "Get-Content .env",
            "cat .env",
            "Get-Location | Out-File list.txt",
            "git diff",
            "cargo test",
            "Start-Process app -Verb RunAs",
            "Invoke-WebRequest https://example.com",
        ] {
            let gates = policy.gates("pwsh", &json!({"command":cmd})).unwrap();
            assert_eq!(gates[0].state, State::Ask, "{cmd}");
        }

        // 2. Redirection and non-simple syntax MUST floor to synthetic Ask
        let floored_cases = [
            "git diff > file.txt",
            "git diff >> file.txt",
            "git diff < input.txt",
            "git diff $file",
            "git diff $(Get-Date)",
            "& git diff",
            "powershell -enc SQBFAFgA...",
            "pwsh -enc SQBFAFgA...",
            "iex $cmd",
            "Invoke-Expression $cmd",
            "if ($true) { git diff }",
        ];
        for cmd in floored_cases {
            let gates = policy.gates("pwsh", &json!({"command": cmd})).unwrap();
            assert_eq!(
                gates[0].state,
                State::Ask,
                "expected floored Ask for non-simple command '{cmd}', got: {gates:?}"
            );
            assert!(
                gates[0].request_only,
                "expected request_only=true for '{cmd}'"
            );
            assert_eq!(gates[0].rule, "pwsh: <opaque-pwsh-script>");
        }

        // 3. Destructive deletion, formatting, disk operations, and cargo publish are Denied
        let denied_cases = [
            ("Remove-Item file.txt", "Remove-Item *"),
            ("remove-item file.txt", "Remove-Item *"),
            ("REMOVE-ITEM file.txt", "Remove-Item *"),
            ("rm -Force file", "rm *"),
            ("rM -Force file", "rm *"),
            ("del /f /q C:\\", "del *"),
            ("DEL C:\\file", "del *"),
            ("erase file.txt", "erase *"),
            ("rd /s C:\\dir", "rd *"),
            ("ri file.txt", "ri *"),
            ("rmdir C:\\dir", "rmdir *"),
            ("format C:", "format *"),
            ("FORMAT C:", "format *"),
            ("format.com C:", "format *"),
            ("diskpart", "diskpart *"),
            ("Clear-Disk -Number 1", "Clear-Disk *"),
            ("Initialize-Disk -Number 1", "Initialize-Disk *"),
            ("Format-Volume -DriveLetter D", "Format-Volume *"),
            (
                "Remove-Partition -DiskNumber 1 -PartitionNumber 2",
                "Remove-Partition *",
            ),
            ("Remove-Volume -DriveLetter E", "Remove-Volume *"),
            ("cargo publish --locked", "cargo publish *"),
            ("git status && Remove-Item foo", "Remove-Item *"),
            ("git diff > file && rm -rf foo", "rm *"),
            ("Write-Host $(rm foo)", "rm *"),
            ("& { Remove-Item foo }", "Remove-Item *"),
            ("Get-ChildItem | Remove-Item", "Remove-Item *"),
            (
                "Microsoft.PowerShell.Management\\Remove-Item foo",
                "Remove-Item *",
            ),
            ("r`m foo", "rm *"),
            ("Remove-Item \"unclosed quote", "Remove-Item *"),
        ];
        for (cmd, _) in denied_cases {
            let gates = policy.gates("pwsh", &json!({"command": cmd})).unwrap();
            assert_eq!(
                gates[0].state,
                State::Deny,
                "expected Deny for '{cmd}', got: {gates:?}"
            );
        }

        // 4. Exact session approval allows opaque/redirection command without blanket grant and without loop
        let opaque_cmd = "git diff > file.txt";
        let initial_gates = policy
            .gates("pwsh", &json!({"command": opaque_cmd}))
            .unwrap();
        assert_eq!(initial_gates[0].state, State::Ask);
        assert!(initial_gates[0].request_only);

        let session_rule = policy.session_rule(&initial_gates[0]);
        let approved_policy = policy.clone().with_session(vec![session_rule]);

        let approved_gates = approved_policy
            .gates("pwsh", &json!({"command": opaque_cmd}))
            .unwrap();
        assert_eq!(
            approved_gates[0].state,
            State::Allow,
            "session approved opaque command should be Allow without looping"
        );

        // Different redirection still prompts (no blanket granting)
        let other_cmd = "git diff > other.txt";
        let other_gates = approved_policy
            .gates("pwsh", &json!({"command": other_cmd}))
            .unwrap();
        assert_eq!(other_gates[0].state, State::Ask);

        // Session approval cannot bypass denial
        let hijacked_cmd = "git diff > file.txt && rm -rf foo";
        let hijacked_gates = approved_policy
            .gates("pwsh", &json!({"command": hijacked_cmd}))
            .unwrap();
        assert_eq!(hijacked_gates[0].state, State::Deny);

        // 5. Blanket Session('*') does NOT suppress opacity floor
        let blanket_policy = policy
            .clone()
            .with_session(vec![Rule::session("pwsh", "*")]);
        let simple_gates = blanket_policy
            .gates("pwsh", &json!({"command": "git diff"}))
            .unwrap();
        assert!(simple_gates.iter().all(|gate| gate.state == State::Allow));

        let opaque_blanket_gates = blanket_policy
            .gates("pwsh", &json!({"command": "git diff > file.txt"}))
            .unwrap();
        assert_eq!(
            opaque_blanket_gates[0].state,
            State::Ask,
            "Blanket Session('*') must NOT suppress opacity floor in policy"
        );
        assert!(opaque_blanket_gates[0].request_only);
    }

    #[test]
    fn pwsh_runtime_defaults_allow_only_selected_readonly_operations() {
        let root = tempfile::tempdir().unwrap();
        let defaults = crate::core::config::Config::default().permission;
        let p = policy(defaults.clone(), root.path());
        for command in [
            "Get-Command",
            "Get-Command cargo",
            "Get-Location -Stack",
            "Get-ChildItem",
            "Get-ChildItem -Force | Select-Object Mode,Length,Name",
            "gci -Force | select Name *>$null",
            "Get-ChildItem '目录' | Sort-Object Name | Select-Object -First 10",
            "Get-ChildItem | Group-Object Extension | Select-Object Name,Count",
            "Get-ChildItem | Measure-Object Length -Sum",
            "Get-ChildItem | Get-Member",
            "Get-ChildItem | Get-Unique",
            "Compare-Object old new",
            "Get-Date -Format yyyy-MM-dd",
            "Test-Path ./Cargo.toml",
            "Split-Path ./src/main.rs -Parent",
            "Join-Path ./src main.rs",
        ] {
            let gates = p.gates("pwsh", &json!({"command": command})).unwrap();
            assert!(
                gates.iter().all(|gate| gate.state == State::Allow),
                "{command}: {gates:?}"
            );
        }
        // No broad Get-* grant, path/content bypass, mutation, network or native
        // executable expansion. An allowed stage must not grant a later one.
        for command in [
            "Get-Content .env",
            "cat .env",
            "Get-ItemProperty HKCU:\\Environment",
            "Get-Credential",
            "Get-ChildItem | Out-File report.txt",
            "Get-ChildItem | Remove-Item",
            "Get-ChildItem; Set-Content report.txt changed",
            "Select-Object Name >report.txt",
            "Get-ChildItem | Select-Object @{Name='x';Expression={Remove-Item x}}",
            "Get-ChildItem | ForEach-Object { Remove-Item x }",
            "Invoke-WebRequest https://example.com",
            "Start-Process app",
            "git log --oneline -5 2>$null",
            "UntrustedModule\\Get-ChildItem",
            "C:\\untrusted\\Get-ChildItem.exe",
        ] {
            assert_eq!(
                p.gates("pwsh", &json!({"command": command})).unwrap()[0].state,
                State::Ask,
                "{command}"
            );
        }
        for state in ["ask", "deny"] {
            let mut overridden = defaults.clone();
            overridden["pwsh"]["Get-ChildItem *"] = json!(state);
            let overridden = policy(overridden, root.path());
            assert_eq!(
                overridden
                    .gates("pwsh", &json!({"command": "gci -Force | select Name"}))
                    .unwrap()[0]
                    .state,
                if state == "deny" {
                    State::Deny
                } else {
                    State::Ask
                },
                "{state}"
            );
        }
    }

    #[test]
    fn pwsh_literal_pipeline_policy_approves_each_stage_independently() {
        let root = tempfile::tempdir().unwrap();
        let policy = policy(
            json!({
                "*": "ask",
                "pwsh": {
                    "Get-Location": "allow",
                    "Get-ChildItem *": "allow",
                    "Select-Object *": "allow",
                    "git status *": "allow",
                    "git log *": "allow",
                    "Remove-Item *": "deny"
                }
            }),
            root.path(),
        );
        for command in [
            "Get-Location; Get-ChildItem -Force | Select-Object Mode,Length,Name;",
            "git status --short; git log --oneline -5 2>$null",
            "gci -Force 2>$null | select Name *>$null",
        ] {
            let gates = policy.gates("pwsh", &json!({"command": command})).unwrap();
            assert!(
                gates.iter().all(|gate| gate.state == State::Allow),
                "{command}: {gates:?}"
            );
        }
        let command = "Get-Location | Unknown-Command 2>$null";
        let gates = policy.gates("pwsh", &json!({"command": command})).unwrap();
        assert_eq!(gates[0].state, State::Ask);
        assert!(!gates[0].request_only);
        assert_eq!(gates[0].command.as_deref(), Some("Unknown-Command 2>$null"));
        let approval = policy.session_rule(&gates[0]);
        assert_eq!(approval.pattern, "Unknown-Command 2>$null");
        let approved = policy.with_session(vec![approval]);
        assert_eq!(
            approved
                .gates("pwsh", &json!({"command": command}))
                .unwrap()[0]
                .state,
            State::Allow
        );
        for (script, expected) in [
            ("Get-Location | Another-Command 2>$null", State::Ask),
            ("Get-Location | Unknown-Command 2>file.txt", State::Ask),
            (
                "Get-Location | Unknown-Command 2>$null | rm victim",
                State::Deny,
            ),
            (
                "Get-Location | Unknown-Command 2>$null; rm victim",
                State::Deny,
            ),
        ] {
            assert_eq!(
                approved.gates("pwsh", &json!({"command": script})).unwrap()[0].state,
                expected,
                "{script}"
            );
        }
    }

    #[test]
    fn pwsh_request_derived_stage_approvals_do_not_turn_redirect_stars_into_globs() {
        let root = tempfile::tempdir().unwrap();
        let base = policy(
            json!({
                "*": "ask",
                "pwsh": {"Get-Location": "allow", "Remove-Item *": "deny"}
            }),
            root.path(),
        );
        for prefix in ["", "Get-Location | "] {
            for arguments in ["", "'literal*?' "] {
                let command = format!("{prefix}git branch {arguments}*>$null");
                let gates = base.gates("pwsh", &json!({"command": command})).unwrap();
                assert_eq!(gates[0].state, State::Ask);
                let approval = base.session_rule(&gates[0]);
                assert!(approval.literal_command);
                let approved = base.clone().with_session(vec![approval]);
                assert_eq!(
                    approved
                        .gates("pwsh", &json!({"command": command}))
                        .unwrap()[0]
                        .state,
                    State::Allow
                );
                let modified = format!("{prefix}git branch {arguments}-D important *>$null");
                assert_eq!(
                    approved
                        .gates("pwsh", &json!({"command": modified}))
                        .unwrap()[0]
                        .state,
                    State::Ask
                );
                let denied = format!("{command} | Remove-Item victim");
                assert_eq!(
                    approved.gates("pwsh", &json!({"command": denied})).unwrap()[0].state,
                    State::Deny
                );
            }
        }
    }

    #[test]
    fn pwsh_native_arguments_do_not_inherit_case_changed_approvals() {
        let root = tempfile::tempdir().unwrap();
        let p = policy(
            json!({"pwsh": {"*": "ask", "git branch -d *": "allow"}}),
            root.path(),
        );
        for p in [
            p.clone(),
            p.with_session(vec![Rule::session("pwsh", "git branch -d *")]),
        ] {
            for (command, expected) in [
                ("git branch -d topic", State::Allow),
                ("GIT branch -d topic", State::Allow),
                ("git branch -D topic", State::Ask),
                ("git branch -d topic; git branch -D other", State::Ask),
            ] {
                let gates = p.gates("pwsh", &json!({"command": command})).unwrap();
                assert_eq!(gates[0].state, expected, "{command}");
            }
        }
    }

    #[test]
    fn pwsh_legacy_aliases_cannot_grant_native_commands() {
        let root = tempfile::tempdir().unwrap();
        for (cmdlet, alias, command) in [
            ("Set-Content", "sc", "sc stop Spooler"),
            ("Invoke-WebRequest", "curl", "curl https://example.com"),
            ("Invoke-WebRequest", "wget", "wget https://example.com"),
        ] {
            let pattern = format!("{cmdlet} *");
            let p = policy(
                json!({"pwsh": {"*": "ask", &pattern: "allow"}}),
                root.path(),
            );
            for p in [
                p.clone(),
                p.with_session(vec![Rule::session("pwsh", &pattern)]),
            ] {
                let gates = p.gates("pwsh", &json!({"command": command})).unwrap();
                assert_eq!(gates[0].state, State::Ask, "{command}");
            }
            // Legacy equivalences remain deny-only, including the reverse direction.
            for (denied_name, attempted_name) in [(cmdlet, alias), (alias, cmdlet)] {
                let p = policy(
                    json!({"pwsh": {"*": "allow", format!("{denied_name} *"): "deny"}}),
                    root.path(),
                );
                let gates = p
                    .gates(
                        "pwsh",
                        &json!({"command": format!("{attempted_name} argument")}),
                    )
                    .unwrap();
                assert_eq!(gates[0].state, State::Deny, "{attempted_name}");
            }
        }
    }

    #[test]
    fn pwsh_ask_rules_do_not_change_read_or_bash_decisions() {
        let root = tempfile::tempdir().unwrap();
        let p = policy(
            json!({
                "*": "allow",
                "bash": { "*": "allow" },
                "read": { "*": "allow" },
                "pwsh": {
                    "*": "ask",
                    "Remove-Item *": "deny",
                    "rm *": "deny"
                }
            }),
            root.path(),
        );

        // Read surface remains Allow and is NOT overridden by pwsh rules
        let read_gates = p.gates("read", &json!({"path": "file.txt"})).unwrap();
        assert!(
            read_gates.iter().all(|gate| gate.state == State::Allow),
            "expected Allow for read, got: {read_gates:?}"
        );

        // Bash surface remains Allow and is NOT overridden by pwsh rules
        let bash_gates = p.gates("bash", &json!({"command": "rm file.txt"})).unwrap();
        assert!(
            bash_gates.iter().all(|gate| gate.state == State::Allow),
            "expected Allow for bash rm, got: {bash_gates:?}"
        );

        // Pwsh surface correctly evaluates under pwsh rules
        let pwsh_rm_gates = p.gates("pwsh", &json!({"command": "rm file.txt"})).unwrap();
        assert_eq!(
            pwsh_rm_gates[0].state,
            State::Deny,
            "expected Deny for pwsh rm, got: {pwsh_rm_gates:?}"
        );

        let pwsh_ask_gates = p.gates("pwsh", &json!({"command": "cargo build"})).unwrap();
        assert_eq!(
            pwsh_ask_gates[0].state,
            State::Ask,
            "expected Ask for pwsh cargo build, got: {pwsh_ask_gates:?}"
        );
    }
}
