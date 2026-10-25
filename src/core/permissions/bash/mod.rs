//! The bash analysis pipeline: one parse, three slices, one verdict fold.
//!
//! Parsing is the expensive step, so a `BashProgram` performs it once and
//! eagerly resolves the command units, the external paths, and the path-rule
//! candidates so the gates cannot disagree about what the command says.

pub mod commands;
pub mod effects;
pub mod nested;
pub mod paths;
pub mod redirect;
pub mod salvage;
pub mod text;
pub mod tokens;
pub mod wrappers;

#[cfg(test)]
pub mod test_support;

use std::path::Path;

use anyhow::{Context, Result};

use crate::core::permissions::rule::{Check, Rule, State};

use commands::{BashCommand, collect_commands, collect_salvaged_commands};
use paths::{BashExternalPath, BashPathRuleCandidate, PathResolver, ResolvedPaths};
use text::Shell;

/// The synthetic pattern recorded when an unparseable command fails closed.
const UNPARSEABLE_SENTINEL: &str = "<unparseable-bash-command>";
/// The synthetic pattern recorded when a unit the parse could not resolve is floored.
const UNPARSED_SUBTREE_SENTINEL: &str = "<unparsed-bash-subtree>";

/// A bash command parsed once into a born-ready representation.
pub struct BashProgram {
    command: String,
    commands: Vec<BashCommand>,
    external: Vec<BashExternalPath>,
    rules: Vec<BashPathRuleCandidate>,
}

impl BashProgram {
    /// Parse a bash command and resolve all three slices eagerly.
    pub fn parse(command: &str, cwd: &Path, home: &Path) -> Result<Self> {
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&tree_sitter_bash::LANGUAGE.into())?;
        let tree = parser
            .parse(command, None)
            .context("Cannot parse bash command")?;
        let shell = Shell {
            home: home.to_string_lossy().into_owned(),
            pwd: cwd.to_string_lossy().into_owned(),
        };
        let salvaged = salvage::salvaged_roots(tree.root_node(), command);
        let mut commands = collect_commands(tree.root_node(), command, &shell);
        for (text, tree) in &salvaged {
            commands.extend(collect_salvaged_commands(tree.root_node(), text, &shell));
        }
        let ResolvedPaths { external, rules } =
            PathResolver::new(cwd, home, shell).resolve(command, tree.root_node(), &salvaged);
        Ok(Self {
            command: command.to_string(),
            commands,
            external,
            rules,
        })
    }

    /// The source command string this program was parsed from.
    pub fn command(&self) -> &str {
        &self.command
    }

    /// The command-pattern units of the chain, in source order.
    pub fn commands(&self) -> &[BashCommand] {
        &self.commands
    }

    /// Deduplicated accesses resolving outside the working directory.
    pub fn external_paths(&self) -> &[BashExternalPath] {
        &self.external
    }

    /// Path-rule candidates paired with their policy lookup values.
    pub fn path_candidates(&self) -> &[BashPathRuleCandidate] {
        &self.rules
    }

    /// True when the command has genuinely nothing to gate: empty,
    /// whitespace-only, or only comment lines.
    pub fn is_trivially_empty(&self) -> bool {
        self.command
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .all(|line| line.starts_with('#'))
    }
}

/// The `bash` surface's verdict for a parsed program, given a resolver that
/// evaluates one command string (with its other spellings) against the rules.
///
/// A wrapper unit whose own text resolved to `allow` is floored to a synthetic
/// `ask`, unless the enumerator established that the floor has no reason left to
/// hold; a unit the parse could not resolve is floored the same way, naming the
/// whole command so the user judges the text that actually runs.
pub fn resolve_command_check<F>(program: &BashProgram, resolve: F) -> Check
where
    F: Fn(&str, &[String]) -> Rule,
{
    let command = program.command();
    if program.is_trivially_empty() {
        return check_from_rule(
            "bash",
            "bash",
            &resolve(command, &[]),
            Some(command.to_string()),
        );
    }

    let has_primary = program.commands().iter().any(|unit| !unit.salvaged);
    if !has_primary {
        // The primary parse matched nothing, so the whole command string is the
        // only surface an explicit `deny` can reach.
        let whole = check_from_rule(
            "bash",
            "bash",
            &resolve(command, &[]),
            Some(command.to_string()),
        );
        if whole.state == State::Deny {
            return whole;
        }
        if program.commands().is_empty() {
            return Check::synthetic("bash", "bash", UNPARSEABLE_SENTINEL)
                .with_command(Some(command.to_string()));
        }
    }

    let results: Vec<Check> = program
        .commands()
        .iter()
        .map(|unit| resolve_unit(unit, command, &resolve))
        .collect();
    crate::core::permissions::rule::most_restrictive(results).unwrap_or_else(|| {
        check_from_rule(
            "bash",
            "bash",
            &resolve(command, &[]),
            Some(command.to_string()),
        )
    })
}

fn resolve_unit<F>(unit: &BashCommand, command: &str, resolve: &F) -> Check
where
    F: Fn(&str, &[String]) -> Rule,
{
    let rule = resolve(&unit.text, &unit.spellings);
    let default_query = unit.query_only && !rule.layer.is_explicit() && rule.state == State::Ask;
    let mut base = check_from_rule("bash", "bash", &rule, Some(unit.text.clone()));
    // Lookup-only builtins need no approval by default. Explicit bash rules and
    // every path, redirect, nested-command and unresolved-parse gate still apply.
    if default_query {
        base.state = State::Allow;
    }
    let floored = match (unit.wrapper_kind, base.state, unit.floor_exemption) {
        (Some(_), State::Allow, Some(_)) => {
            // The wrapper's floor no longer holds: the unit is decided by the
            // rules of the command it runs.
            let inner = unit.executed_unit.clone().unwrap_or_default();
            let mut check = check_from_rule(
                "bash",
                "bash",
                &resolve(&inner, &[]),
                Some(unit.text.clone()),
            );
            check.command = Some(unit.text.clone());
            check.floor = unit.floor_exemption;
            check
        }
        (Some(kind), State::Allow, None) => {
            let mut check = Check::synthetic("bash", "bash", wrappers::wrapper_sentinel(kind));
            check.command = Some(unit.text.clone());
            check.executed_unit = unit.executed_unit.clone();
            check
        }
        _ => base,
    };
    let floored = if unit.parse_unresolved && floored.state == State::Allow {
        // Recovered structure is not evidence of what runs.
        let mut check = Check::synthetic("bash", "bash", UNPARSED_SUBTREE_SENTINEL);
        check.command = Some(command.to_string());
        check
    } else {
        floored
    };
    let mut check = floored;
    check.context = unit.context;
    if check.executed_unit.is_none() {
        check.executed_unit = unit.executed_unit.clone();
    }
    check
}

fn check_from_rule(tool: &str, surface: &str, rule: &Rule, value: Option<String>) -> Check {
    Check::from_rule(tool, surface, rule, value.clone()).with_command(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::permissions::rule::{Floor, Layer, Rule, State};

    fn resolve_with(rules: &[Rule], command: &str, _spellings: &[String]) -> Rule {
        crate::core::permissions::rule::evaluate("bash", command, rules, Path::new("/home/test"))
    }

    #[test]
    fn every_command_in_a_chain_is_evaluated_and_the_worst_wins() {
        let root = tempfile::tempdir().unwrap();
        let rules = vec![
            Rule::new("*", "*", State::Allow).layer(Layer::Default),
            Rule::new("bash", "*", State::Allow),
            Rule::new("bash", "rm *", State::Deny),
        ];
        let command = "cd /tmp && rm -rf x";
        let program = BashProgram::parse(command, root.path(), Path::new("/home/test")).unwrap();
        let check = resolve_command_check(&program, |command, spellings| {
            resolve_with(&rules, command, spellings)
        });
        assert_eq!(check.state, State::Deny);
        assert_eq!(check.pattern.as_deref(), Some("rm *"));
    }

    #[test]
    fn cd_into_the_working_directory_produces_one_plain_ask() {
        // The reported defect: `cd <cwd>` was treated as an unanalyzable
        // indirect command and denied outright, or asked about twice.
        let root = tempfile::tempdir().unwrap();
        let example: serde_json::Value =
            serde_json::from_str(include_str!("../../../../tests/fixtures/config.json")).unwrap();
        let policy = crate::core::permissions::Policy::new(
            &example["permission"],
            root.path(),
            Path::new("/home/test"),
            Vec::new(),
        )
        .unwrap();
        for command in [
            format!("cd {}", root.path().display()),
            format!("cd {} && cargo test", root.path().display()),
        ] {
            let gates = policy
                .gates("bash", &serde_json::json!({"command": command}))
                .unwrap();
            assert_eq!(gates.len(), 1, "{command}: {gates:?}");
            assert_eq!(gates[0].state, State::Ask, "{command}");
            assert_eq!(gates[0].rule, "bash: *", "{command}");
            assert!(!gates[0].request_only, "{command}");
            assert!(
                gates.iter().all(|gate| gate.state != State::Deny),
                "{command}: {gates:?}"
            );
        }
    }

    #[test]
    fn the_default_policy_asks_once_per_command_unit() {
        // The default policy carries no path rules at all, so the only gate a
        // plain command meets is the command rule itself.
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("src")).unwrap();
        let policy = crate::core::permissions::Policy::new(
            &serde_json::json!({"*": "ask"}),
            root.path(),
            Path::new("/home/test"),
            Vec::new(),
        )
        .unwrap();
        for command in [
            format!("cd {}", root.path().display()),
            format!("cd {} && cargo test", root.path().display()),
            "ls".to_string(),
            "cat Cargo.toml".to_string(),
        ] {
            let gates = policy
                .gates("bash", &serde_json::json!({"command": command}))
                .unwrap();
            assert_eq!(gates.len(), 1, "{command}: {gates:?}");
            assert_eq!(gates[0].state, State::Ask, "{command}");
        }
    }

    #[test]
    fn opaque_wrappers_are_floored_to_an_approvable_ask() {
        let root = tempfile::tempdir().unwrap();
        let rules = vec![
            Rule::new("*", "*", State::Allow).layer(Layer::Default),
            Rule::new("bash", "*", State::Allow),
            Rule::new("bash", "rm *", State::Deny),
        ];
        for command in ["eval 'rm -rf x'", "bash -c 'rm -rf x'"] {
            let program =
                BashProgram::parse(command, root.path(), Path::new("/home/test")).unwrap();
            let check = resolve_command_check(&program, |command, spellings| {
                resolve_with(&rules, command, spellings)
            });
            assert_eq!(check.state, State::Ask, "{command}");
            assert!(check.request_only, "{command}");
            assert_eq!(check.rule, "bash: <opaque-bash-wrapper>", "{command}");
        }
    }

    #[test]
    fn wrapper_floors_lift_for_proven_readers_and_execution_modifiers() {
        let root = tempfile::tempdir().unwrap();
        let rules = vec![
            Rule::new("*", "*", State::Allow).layer(Layer::Default),
            Rule::new("bash", "*", State::Allow),
        ];
        // A pure reader behind a wrapper is read-only whatever it is fed, and a
        // wrapper that only changes how the command runs keeps the command's own
        // verdict - so neither needs a prompt.
        for command in ["xargs grep -l foo", "timeout 5 ls", "nohup ls -la"] {
            let program =
                BashProgram::parse(command, root.path(), Path::new("/home/test")).unwrap();
            let check = resolve_command_check(&program, |command, spellings| {
                resolve_with(&rules, command, spellings)
            });
            assert_eq!(check.state, State::Allow, "{command}");
        }
        // A wrapper around a write-capable command keeps its floor.
        for command in ["nohup rm -rf x", "sudo rm -rf x", "xargs sort -o out.txt"] {
            let program =
                BashProgram::parse(command, root.path(), Path::new("/home/test")).unwrap();
            let check = resolve_command_check(&program, |command, spellings| {
                resolve_with(&rules, command, spellings)
            });
            assert_eq!(check.state, State::Ask, "{command}");
            assert!(check.request_only, "{command}");
        }
    }

    #[test]
    fn an_execution_modifier_inherits_the_inner_commands_verdict() {
        // A modifier only changes *how* the visible command runs, so the unit is
        // decided by that command's own rule - including a denial.
        let root = tempfile::tempdir().unwrap();
        let rules = vec![
            Rule::new("*", "*", State::Allow).layer(Layer::Default),
            Rule::new("bash", "*", State::Allow),
            Rule::new("bash", "rm *", State::Deny),
        ];
        for command in ["timeout 5 rm -rf x", "nice -n 5 rm -rf x"] {
            let program =
                BashProgram::parse(command, root.path(), Path::new("/home/test")).unwrap();
            let check = resolve_command_check(&program, |command, spellings| {
                resolve_with(&rules, command, spellings)
            });
            assert_eq!(check.state, State::Deny, "{command}");
            assert_eq!(check.pattern.as_deref(), Some("rm *"), "{command}");
            assert_eq!(check.floor, Some(Floor::ExecutionModifier));
        }
        // An indirection wrapper's floor holds instead: the human decides, and
        // the prompt names the command that actually runs.
        let program =
            BashProgram::parse("nohup rm -rf x", root.path(), Path::new("/home/test")).unwrap();
        let check = resolve_command_check(&program, |command, spellings| {
            resolve_with(&rules, command, spellings)
        });
        assert_eq!(check.state, State::Ask);
        assert!(check.request_only);
        assert_eq!(check.executed_unit.as_deref(), Some("rm -rf x"));
    }

    #[test]
    fn unparseable_commands_fail_closed_to_ask() {
        let root = tempfile::tempdir().unwrap();
        let rules = vec![Rule::new("*", "*", State::Allow).layer(Layer::Default)];
        let command = "cat <> rw.txt";
        let program = BashProgram::parse(command, root.path(), Path::new("/home/test")).unwrap();
        let check = resolve_command_check(&program, |command, spellings| {
            resolve_with(&rules, command, spellings)
        });
        assert_eq!(check.state, State::Ask);
        assert!(check.request_only);
    }

    #[test]
    fn nested_denials_cannot_ride_a_permissive_outer_rule() {
        let root = tempfile::tempdir().unwrap();
        let rules = vec![
            Rule::new("*", "*", State::Allow).layer(Layer::Default),
            Rule::new("bash", "*", State::Allow),
            Rule::new("bash", "rm *", State::Deny),
        ];
        for command in ["echo ok; rm file", "echo $(rm file)"] {
            let program =
                BashProgram::parse(command, root.path(), Path::new("/home/test")).unwrap();
            let check = resolve_command_check(&program, |command, spellings| {
                resolve_with(&rules, command, spellings)
            });
            assert_eq!(check.state, State::Deny, "{command}");
        }
    }

    #[test]
    fn paths_are_checked_in_their_proven_direction() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("secret.txt"), "x").unwrap();
        let command = "cat secret.txt && printf x > out.txt";
        let program = BashProgram::parse(command, root.path(), Path::new("/home/test")).unwrap();
        let candidates: Vec<(&str, bool)> = program
            .path_candidates()
            .iter()
            .map(|candidate| (candidate.token.as_str(), tokens::is_read(candidate.effect)))
            .collect();
        assert!(candidates.contains(&("secret.txt", true)), "{candidates:?}");
        assert!(candidates.contains(&("out.txt", false)), "{candidates:?}");
    }

    #[test]
    fn command_builtin_wrapper_floors_and_explicit_rules() {
        let root = tempfile::tempdir().unwrap();
        let rules = vec![
            Rule::new("*", "*", State::Allow).layer(Layer::Default),
            Rule::new("bash", "*", State::Allow),
            Rule::new("bash", "command -v *", State::Allow),
        ];

        // Lookup operands are names, not commands to unwrap or execute.
        for command in ["command -v cargo", "command -V cargo", "command -v ls"] {
            let program =
                BashProgram::parse(command, root.path(), Path::new("/home/test")).unwrap();
            let check = resolve_command_check(&program, |cmd, spellings| {
                resolve_with(&rules, cmd, spellings)
            });
            assert_eq!(check.state, State::Allow, "{command}");
            assert_eq!(check.executed_unit, None, "{command}");
            assert_eq!(check.floor, None, "{command}");
            assert!(!check.request_only, "{command}");
        }

        // When the peeled target is in pure-reader core (e.g. ls), the indirection
        // floor lifts via CoreReader and resolves inner command permissions instead.
        let program =
            BashProgram::parse("command ls", root.path(), Path::new("/home/test")).unwrap();
        let check = resolve_command_check(&program, |cmd, spellings| {
            resolve_with(&rules, cmd, spellings)
        });
        assert_eq!(check.state, State::Allow);
        assert_eq!(check.rule, "bash: *");
        assert_eq!(check.floor, Some(Floor::CoreReader));
        assert_eq!(check.executed_unit.as_deref(), Some("ls"));
        assert!(!check.request_only);
    }
}
