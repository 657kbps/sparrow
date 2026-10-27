//! The PowerShell analysis pipeline: command units, case-insensitivity, and fail-closed checks.
//!
//! Evaluates PowerShell scripts against policy without relying on bash grammar,
//! recognizing cmdlets and aliases case-insensitively. Enforces a conservative
//! synthetic Ask floor for syntax beyond literal command chains/pipelines and
//! trailing `$null` redirects (such as file writes, dynamic expansions,
//! subexpressions, script blocks and backticks), so high-risk operations cannot
//! hide behind a benign wildcard allow prefix (like `git diff *`).
//!
//! Explicit denials always win. Opaque exact session approvals allow the exact
//! command without blanket granting and without looping.

pub(crate) mod aliases;
mod literal;
pub(crate) mod parser;

use anyhow::Result;

use crate::core::permissions::rule::{Check, Layer, Rule, State};
use parser::PwshUnit;

/// The synthetic pattern recorded when an unparseable PowerShell command fails closed.
pub const UNPARSEABLE_PWSH_SENTINEL: &str = "<unparseable-pwsh-command>";
/// The synthetic pattern recorded when an opaque/compound script or non-simple syntax is floored to ask.
pub const OPAQUE_PWSH_SENTINEL: &str = "<opaque-pwsh-script>";

/// A parsed PowerShell program.
pub struct PwshProgram {
    command: String,
    units: Vec<PwshUnit>,
    literal_units: Vec<PwshUnit>,
    unparseable: bool,
    has_opaque_syntax: bool,
}

impl PwshProgram {
    /// Parse a PowerShell command string into units and safety classifications.
    pub fn parse(command: &str) -> Result<Self> {
        let parsed = parser::parse_script(command);
        Ok(Self {
            command: command.to_string(),
            units: parsed.units,
            literal_units: parsed.literal_units,
            unparseable: parsed.unparseable,
            has_opaque_syntax: parsed.has_opaque_syntax,
        })
    }

    /// The original command string.
    pub fn command(&self) -> &str {
        &self.command
    }

    /// The parsed command units.
    pub fn units(&self) -> &[PwshUnit] {
        &self.units
    }

    /// True when the command had unclosed strings or unmatched delimiters.
    pub fn is_unparseable(&self) -> bool {
        self.unparseable
    }

    /// True when syntax exceeds literal chains/pipelines and trailing null sinks
    /// (file redirects, other variables, subexpressions, script blocks, etc.).
    pub fn has_opaque_syntax(&self) -> bool {
        self.has_opaque_syntax
    }

    /// True when the command contains only comments or whitespace.
    pub fn is_trivially_empty(&self) -> bool {
        parser::strip_leading_comments(&self.command).is_empty()
    }
}

/// Strip leading PowerShell comments and whitespace.
pub fn strip_pwsh_comment_lines(command: &str) -> String {
    parser::strip_leading_comments(command).to_string()
}

/// The `pwsh` surface lookup values: stripped command, then other spellings.
pub fn pwsh_values(command: &str, spellings: &[String]) -> Vec<String> {
    let stripped = strip_pwsh_comment_lines(command);
    let match_value = if stripped.is_empty() {
        command.to_string()
    } else {
        stripped
    };
    let mut values = vec![match_value];
    if !values.iter().any(|value| value == command) {
        values.push(command.to_string());
    }
    for spelling in spellings {
        if !values.contains(spelling) {
            values.push(spelling.clone());
        }
    }
    values
}

/// The `pwsh` surface's verdict for a parsed program, evaluated against rules.
pub fn resolve_pwsh_command_check<F>(program: &PwshProgram, resolve: F) -> Check
where
    F: Fn(&str, &[String]) -> Rule,
{
    let command = program.command();
    if program.is_trivially_empty() {
        return check_from_rule(
            "pwsh",
            "pwsh",
            &resolve(command, &[]),
            Some(command.to_string()),
        );
    }

    // 1. Check if the whole command string matches an explicit deny rule
    let whole = check_from_rule(
        "pwsh",
        "pwsh",
        &resolve(command, &[]),
        Some(command.to_string()),
    );
    if whole.state == State::Deny {
        return whole;
    }

    // 2. Check raw/nested candidates AND normalized stages. Removing a null sink
    // must not evade an argument-specific deny, nor hide a raw-redirection deny.
    for unit in program.units().iter().chain(&program.literal_units) {
        let target = unit.executed_unit.as_deref().unwrap_or(&unit.text);
        let rule = resolve(target, &unit.deny_spellings);
        if rule.state == State::Deny {
            return check_from_rule("pwsh", "pwsh", &rule, Some(unit.text.clone()));
        }
    }

    // 3. Exact Session Approval or Exact Config Rule:
    // Opaque approval requires byte-identical scripts. Command names are case
    // insensitive, but strings and encoded payloads are not. Blanket session
    // patterns MUST NOT suppress the opacity floor.
    let whole_rule = resolve(command, &[]);
    let is_exact = whole_rule.pattern == command;
    if whole_rule.state == State::Allow
        && is_exact
        && matches!(whole_rule.layer, Layer::Session | Layer::Config)
    {
        return check_from_rule("pwsh", "pwsh", &whole_rule, Some(command.to_string()));
    }

    // 4. Fail closed on unparseable commands (unclosed quotes or unmatched delimiters)
    if program.is_unparseable() {
        return Check::synthetic("pwsh", "pwsh", UNPARSEABLE_PWSH_SENTINEL)
            .with_command(Some(command.to_string()));
    }

    // 5. Conservative Ask floor: ANY syntax beyond proven simple literal command units
    // (such as file redirection, dynamic expansions, subexpressions, script blocks,
    // backticks, or assignments) MUST NOT inherit wildcard allow rules.
    if program.has_opaque_syntax() {
        return Check::synthetic("pwsh", "pwsh", OPAQUE_PWSH_SENTINEL)
            .with_command(Some(command.to_string()));
    }

    if program.literal_units.is_empty() {
        return Check::synthetic("pwsh", "pwsh", UNPARSEABLE_PWSH_SENTINEL)
            .with_command(Some(command.to_string()));
    }

    // 6. Every proven literal pipeline stage is independently gated. An allowed
    // prefix never grants a later stage or a second command after a semicolon.
    let results: Vec<Check> = program
        .literal_units
        .iter()
        .map(|unit| {
            let target = unit.executed_unit.as_deref().unwrap_or(&unit.text);
            let rule = resolve(target, &unit.spellings);
            check_from_rule("pwsh", "pwsh", &rule, Some(unit.text.clone()))
        })
        .collect();

    crate::core::permissions::rule::most_restrictive(results).unwrap_or(whole)
}

fn check_from_rule(tool: &str, surface: &str, rule: &Rule, value: Option<String>) -> Check {
    Check::from_rule(tool, surface, rule, value.clone()).with_command(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::permissions::rule::{Rule, State};
    use std::path::Path;

    fn resolve_with(rules: &[Rule], command: &str, spellings: &[String]) -> Rule {
        let values = pwsh_values(command, spellings);
        crate::core::permissions::rule::evaluate_any_value(
            "pwsh",
            &values,
            rules,
            Path::new("/home/test"),
            false,
        )
        .0
    }

    fn default_rules() -> Vec<Rule> {
        vec![
            Rule::new("pwsh", "*", State::Ask),
            Rule::new("pwsh", "Get-ChildItem *", State::Allow),
            Rule::new("pwsh", "dir *", State::Allow),
            Rule::new("pwsh", "ls *", State::Allow),
            Rule::new("pwsh", "gci *", State::Allow),
            Rule::new("pwsh", "Get-Content *", State::Allow),
            Rule::new("pwsh", "cat *", State::Allow),
            Rule::new("pwsh", "git status", State::Allow),
            Rule::new("pwsh", "git diff *", State::Allow),
            Rule::new("pwsh", "cargo check *", State::Allow),
            Rule::new("pwsh", "cargo test *", State::Allow),
            Rule::new("pwsh", "Remove-Item *", State::Deny),
            Rule::new("pwsh", "rm *", State::Deny),
            Rule::new("pwsh", "del *", State::Deny),
            Rule::new("pwsh", "erase *", State::Deny),
            Rule::new("pwsh", "rd *", State::Deny),
            Rule::new("pwsh", "ri *", State::Deny),
            Rule::new("pwsh", "rmdir *", State::Deny),
            Rule::new("pwsh", "format *", State::Deny),
            Rule::new("pwsh", "diskpart *", State::Deny),
            Rule::new("pwsh", "Clear-Disk *", State::Deny),
            Rule::new("pwsh", "cargo publish *", State::Deny),
        ]
    }

    #[test]
    fn test_proven_simple_literal_commands_allowed() {
        let rules = default_rules();
        for cmd in [
            "Get-ChildItem",
            "get-childitem -Path C:\\test",
            "dir",
            "ls",
            "gci",
            "Get-Content ./Cargo.toml",
            "cat ./Cargo.toml",
            "git status",
            "git diff",
            "git diff --stat",
            "cargo check",
            "cargo test --locked",
        ] {
            let prog = PwshProgram::parse(cmd).unwrap();
            let check = resolve_pwsh_command_check(&prog, |c, s| resolve_with(&rules, c, s));
            assert_eq!(
                check.state,
                State::Allow,
                "Expected allow for simple command '{cmd}', got: {check:?}"
            );
        }
    }

    #[test]
    fn test_redirection_and_non_simple_syntax_floors_to_ask_not_inheriting_glob_allow() {
        let rules = default_rules();
        let non_simple_cases = [
            "git diff > file.txt",
            "git diff >> file.txt",
            "git diff < input.txt",
            "git diff $file",
            "git diff $(Get-Date)",
            "git diff `\n  --stat",
            "& git diff",
            "$x = 1; git diff",
            "git diff # inline comment",
            "iex $cmd",
            "powershell -enc ...",
            "if ($true) { git diff }",
        ];
        for cmd in non_simple_cases {
            let prog = PwshProgram::parse(cmd).unwrap();
            let check = resolve_pwsh_command_check(&prog, |c, s| resolve_with(&rules, c, s));
            assert_eq!(
                check.state,
                State::Ask,
                "Expected non-simple command '{cmd}' to floor to Ask, got: {check:?}"
            );
            assert!(
                check.request_only,
                "Expected request_only=true for non-simple '{cmd}'"
            );
            assert_eq!(check.rule, "pwsh: <opaque-pwsh-script>");
        }
    }

    #[test]
    fn literal_pipelines_and_null_redirects_respect_stage_rules() {
        let mut rules = default_rules();
        rules.extend([
            Rule::new("pwsh", "Get-Location", State::Allow),
            Rule::new("pwsh", "Select-Object *", State::Allow),
            Rule::new("pwsh", "git status *", State::Allow),
            Rule::new("pwsh", "git log *", State::Allow),
        ]);
        for command in [
            "Get-Location; Get-ChildItem -Force | Select-Object Mode,Length,Name;",
            "git status --short; git log --oneline -5 2>$null",
            "gci -Force | select Mode,Length,Name *>$NULL",
            "get-location 2> $null | select Path 3>$null",
            "git diff --stat 2>$null >$null; git status",
        ] {
            let program = PwshProgram::parse(command).unwrap();
            assert!(!program.has_opaque_syntax(), "{command}");
            let check = resolve_pwsh_command_check(&program, |c, s| resolve_with(&rules, c, s));
            assert_eq!(check.state, State::Allow, "{command}: {check:?}");
        }
        for command in [
            "Get-ChildItem | Out-File report.txt",
            "git diff | Unknown-Command | Select-Object Name",
            "git diff 2>$null; Start-Process app",
        ] {
            let program = PwshProgram::parse(command).unwrap();
            let check = resolve_pwsh_command_check(&program, |c, s| resolve_with(&rules, c, s));
            assert_eq!(check.state, State::Ask, "{command}: {check:?}");
            assert!(!check.request_only, "Every stage is literal: {command}");
        }
        // A stream digit must touch '>'; otherwise it remains a native argument.
        let program = PwshProgram::parse("git status 2 >$null").unwrap();
        let exact = [
            Rule::new("pwsh", "*", State::Ask),
            Rule::new("pwsh", "git status", State::Allow),
        ];
        assert_eq!(
            resolve_pwsh_command_check(&program, |c, s| resolve_with(&exact, c, s)).state,
            State::Ask
        );
    }

    #[test]
    fn pipelines_and_null_sinks_preserve_raw_and_normalized_denials() {
        let mut rules = default_rules();
        rules.extend([
            Rule::new("pwsh", "Get-Location", State::Deny),
            Rule::new("pwsh", "git status 2>*", State::Deny),
            Rule::new("pwsh", "git log --oneline -5", State::Deny),
        ]);
        for command in [
            "Get-Location 2>$null",
            "gl 3>$null",
            "git status 2>$null",
            "git log --oneline -5 2>$null",
            "Get-ChildItem | Remove-Item",
            "Get-ChildItem 2>$null | rm victim 3>$null",
            "git diff 2>$null; Remove-Item victim",
            "Write-Output $(rm victim) 2>$null",
            "& { Remove-Item victim } 2>$null",
            "r`m victim 2>$null",
            r"Microsoft.PowerShell.Management\Remove-Item victim 2>$null",
        ] {
            let program = PwshProgram::parse(command).unwrap();
            assert_eq!(
                resolve_pwsh_command_check(&program, |c, s| resolve_with(&rules, c, s)).state,
                State::Deny,
                "{command}"
            );
            let mut exact = rules.clone();
            exact.push(Rule::session("pwsh", command));
            // Nested/unit denials still beat an exact whole-pipeline approval.
            if command.contains('|') || command.contains(';') {
                assert_eq!(
                    resolve_pwsh_command_check(&program, |c, s| resolve_with(&exact, c, s)).state,
                    State::Deny,
                    "{command}"
                );
            }
        }
    }

    #[test]
    fn unsupported_pipeline_syntax_cannot_inherit_blanket_allows() {
        let rules = [Rule::new("pwsh", "*", State::Allow)];
        for command in [
            "git status |",
            "| git status",
            "git status || git diff",
            "git status && git diff",
            "git status & git diff",
            "git status 2>&1 | Select-Object Name",
            "git status >>$null",
            "git status >$null.txt",
            "git status >'$null'",
            "git status >${null}",
            "git status >$null extra",
            "git status --% 2>$null",
            "git status | Select-Object @{Name='x';Expression={Get-Location}}",
            "git status | pwsh -Command Get-Location",
            "git status $(Get-Location)",
            "git status 2>$null\nGet-Location",
            "r\"m\" victim | Select-Object Name",
        ] {
            let program = PwshProgram::parse(command).unwrap();
            let check = resolve_pwsh_command_check(&program, |c, s| resolve_with(&rules, c, s));
            assert_eq!(check.state, State::Ask, "{command}: {check:?}");
            assert!(check.request_only, "{command}");
        }
    }

    #[test]
    fn null_sink_matching_preserves_specific_asks_and_rule_order() {
        let command = "git status 2>$null";
        let program = PwshProgram::parse(command).unwrap();
        let mut rules = vec![
            Rule::new("pwsh", "*", State::Ask),
            Rule::new("pwsh", "git status", State::Allow),
            Rule::new("pwsh", "git status 2>*", State::Ask),
        ];
        assert_eq!(
            resolve_pwsh_command_check(&program, |c, s| resolve_with(&rules, c, s)).state,
            State::Ask
        );
        rules.push(Rule::session("pwsh", command));
        assert_eq!(
            resolve_pwsh_command_check(&program, |c, s| resolve_with(&rules, c, s)).state,
            State::Allow
        );
        let other = PwshProgram::parse("git status 2>$null | Unknown-Command").unwrap();
        assert_eq!(
            resolve_pwsh_command_check(&other, |c, s| resolve_with(&rules, c, s)).state,
            State::Ask
        );
    }

    #[test]
    fn test_opaque_exact_session_approval_allows_and_does_not_loop() {
        let mut rules = default_rules();
        let cmd = "git diff > file.txt";

        // Initial check without session approval: floors to Ask
        let prog = PwshProgram::parse(cmd).unwrap();
        let initial_check = resolve_pwsh_command_check(&prog, |c, s| resolve_with(&rules, c, s));
        assert_eq!(initial_check.state, State::Ask);
        assert!(initial_check.request_only);

        // Record exact session approval
        rules.push(Rule::session("pwsh", cmd));

        // Subsequent check: exact session approval must be Allowed without looping
        let approved_check = resolve_pwsh_command_check(&prog, |c, s| resolve_with(&rules, c, s));
        assert_eq!(
            approved_check.state,
            State::Allow,
            "Approved command should be Allowed, got: {approved_check:?}"
        );

        // Different command with redirection still asks (no blanket grant)
        let other_cmd = "git diff > other.txt";
        let other_prog = PwshProgram::parse(other_cmd).unwrap();
        let other_check =
            resolve_pwsh_command_check(&other_prog, |c, s| resolve_with(&rules, c, s));
        assert_eq!(
            other_check.state,
            State::Ask,
            "Unapproved redirection '{other_cmd}' must ask"
        );
    }

    #[test]
    fn opaque_session_approvals_are_byte_exact_even_with_leading_comments() {
        let command = "# explanation\npwsh -EncodedCommand aBc";
        let mut rules = default_rules();
        rules.push(Rule::session("pwsh", command));
        for (script, expected) in [
            (command, State::Allow),
            ("# explanation\npwsh -EncodedCommand AbC", State::Ask),
        ] {
            let program = PwshProgram::parse(script).unwrap();
            assert_eq!(
                resolve_pwsh_command_check(&program, |c, s| resolve_with(&rules, c, s)).state,
                expected
            );
        }
    }

    #[test]
    fn literal_data_is_not_denied_as_executed_code() {
        let mut rules = default_rules();
        rules.push(Rule::new("pwsh", "Write-Output *", State::Allow));
        for script in [
            "Write-Output 'rm foo'",
            "Write-Output \"Remove-Item foo\"",
            "Get-Command 'pwsh'",
        ] {
            let program = PwshProgram::parse(script).unwrap();
            let check = resolve_pwsh_command_check(&program, |c, s| resolve_with(&rules, c, s));
            assert_ne!(check.state, State::Deny, "{script}");
        }
    }

    #[test]
    fn test_blanket_session_star_does_not_suppress_opacity_floor() {
        let mut rules = default_rules();
        // Add blanket Session('*') rule
        rules.push(Rule::session("pwsh", "*"));

        // Simple literal command is allowed by the blanket session rule
        let simple_prog = PwshProgram::parse("git status").unwrap();
        let simple_check =
            resolve_pwsh_command_check(&simple_prog, |c, s| resolve_with(&rules, c, s));
        assert_eq!(simple_check.state, State::Allow);

        // Non-simple / redirection command MUST NOT have its opacity floor suppressed by Session('*')
        let opaque_prog = PwshProgram::parse("git diff > file.txt").unwrap();
        let opaque_check =
            resolve_pwsh_command_check(&opaque_prog, |c, s| resolve_with(&rules, c, s));
        assert_eq!(
            opaque_check.state,
            State::Ask,
            "Blanket Session('*') must NOT suppress opacity floor"
        );
        assert!(opaque_check.request_only);
        assert_eq!(opaque_check.rule, "pwsh: <opaque-pwsh-script>");
    }

    #[test]
    fn test_dangerous_casing_aliases_and_subexpressions_denied() {
        let rules = default_rules();
        let denied_cases = [
            "Remove-Item C:\\test",
            "remove-item C:\\test",
            "REMOVE-ITEM C:\\test",
            "rm -Force file",
            "rM -Force file",
            "del /f /q C:\\",
            "DEL C:\\",
            "erase file.txt",
            "rd /s C:\\dir",
            "ri file.txt",
            "rmdir C:\\dir",
            "format C:",
            "FORMAT C:",
            "Clear-Disk -Number 1",
            "cargo publish --locked",
            "git status; Remove-Item foo",
            "git diff&Remove-Item foo",
            "Remove-Item\tfoo",
            "rm\tfoo",
            "# comment\rRemove-Item foo",
            "git status # comment\rRemove-Item foo",
            "git status && del secret.txt",
            "git diff > file && rm -rf foo",
            "Write-Host $(Remove-Item test.txt)",
            "Write-Host \"$(rm foo)\"",
            "& { Remove-Item foo }",
            "Get-ChildItem | Remove-Item",
            "Microsoft.PowerShell.Management\\Remove-Item foo",
            "r`m foo",
            "Remove-Item \"unclosed quote",
        ];
        for cmd in denied_cases {
            let prog = PwshProgram::parse(cmd).unwrap();
            let check = resolve_pwsh_command_check(&prog, |c, s| resolve_with(&rules, c, s));
            assert_eq!(
                check.state,
                State::Deny,
                "Expected '{cmd}' to be Denied, got: {check:?}"
            );
        }
    }

    #[test]
    fn mixed_smart_quotes_cannot_hide_denied_commands() {
        let mut rules = default_rules();
        rules.push(Rule::new("pwsh", "Get-Command *", State::Allow));
        for quote in ['\u{2018}', '\u{2019}', '\u{201a}', '\u{201b}'] {
            let script = format!(
                "Get-Command {quote}Get-Location'; Remove-Item victim.txt; Get-Command 'Get-Location{quote}"
            );
            let program = PwshProgram::parse(&script).unwrap();
            let check = resolve_pwsh_command_check(&program, |c, s| resolve_with(&rules, c, s));
            assert_eq!(check.state, State::Deny, "{script}: {check:?}");
        }
        for quote in ['\u{201c}', '\u{201d}', '\u{201e}'] {
            let script = format!(
                "Get-Command {quote}Get-Location\"; Remove-Item victim.txt; Get-Command \"Get-Location{quote}"
            );
            let program = PwshProgram::parse(&script).unwrap();
            let check = resolve_pwsh_command_check(&program, |c, s| resolve_with(&rules, c, s));
            assert_eq!(check.state, State::Deny, "{script}: {check:?}");
        }
    }

    #[test]
    fn qualified_commands_do_not_inherit_bare_command_allows() {
        let mut rules = default_rules();
        rules.push(Rule::new("pwsh", "Get-Command *", State::Allow));
        rules.push(Rule::new("pwsh", "Get-Location", State::Allow));
        for script in [
            r"C:\untrusted\git status",
            r"C:\untrusted\Get-Location",
            r"C:\untrusted\gcm git",
            r"UntrustedModule\Get-Location",
            r"UntrustedModule\gcm git",
            r"C:/untrusted/git status",
            r"\\server\share\Get-Location",
        ] {
            let program = PwshProgram::parse(script).unwrap();
            let check = resolve_pwsh_command_check(&program, |c, s| resolve_with(&rules, c, s));
            assert_eq!(check.state, State::Ask, "{script}: {check:?}");
        }
        // A rule naming the actual qualified command can still authorize it.
        rules.push(Rule::new(
            "pwsh",
            r"TrustedModule\Get-Command *",
            State::Allow,
        ));
        let program = PwshProgram::parse(r"TrustedModule\Get-Command git").unwrap();
        let check = resolve_pwsh_command_check(&program, |c, s| resolve_with(&rules, c, s));
        assert_eq!(check.state, State::Allow);
    }

    #[test]
    fn test_unparseable_fails_closed() {
        let rules = default_rules();
        let prog = PwshProgram::parse("SomeTool \"unclosed").unwrap();
        let check = resolve_pwsh_command_check(&prog, |c, s| resolve_with(&rules, c, s));
        assert_eq!(check.state, State::Ask);
        assert!(check.request_only);
        assert_eq!(check.rule, "pwsh: <unparseable-pwsh-command>");
    }

    #[test]
    fn test_comments_and_empty() {
        let rules = default_rules();
        let prog_comment = PwshProgram::parse("# comment\nGet-ChildItem").unwrap();
        let check = resolve_pwsh_command_check(&prog_comment, |c, s| resolve_with(&rules, c, s));
        assert_eq!(check.state, State::Allow);

        let prog_empty = PwshProgram::parse("# only comment\n<# block #>").unwrap();
        assert!(prog_empty.is_trivially_empty());
    }
}
