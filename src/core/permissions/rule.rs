//! Pure permission evaluation: rules, rulesets, and most-restrictive resolution.
//!
//! Mirrors pi-permission-system's `src/policy/rule.ts` and
//! `src/policy/restrictiveness.ts`: every config entry, session approval, and
//! synthesized default normalizes into one flat `Rule` list, and `evaluate`
//! scans that list from the end so the last matching rule wins.

use std::path::Path;

/// A permission decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    Allow,
    Ask,
    Deny,
}

impl State {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "allow" => Some(Self::Allow),
            "ask" => Some(Self::Ask),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }
}

/// Which layer contributed a rule. Order is priority: later layers win.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
    /// The synthesized universal catch-all from `permission["*"]`.
    Default,
    /// A rule written in the configuration file.
    Config,
    /// A rule recorded by an interactive session approval.
    Session,
}

impl Layer {
    pub fn is_explicit(self) -> bool {
        matches!(self, Self::Config | Self::Session)
    }
}

/// A single permission rule - the atomic unit of policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    /// The permission surface: `bash`, `read`, `mcp`, `path_read`, ...
    pub surface: String,
    /// The match pattern: a command glob, tool name, path, or `*`.
    pub pattern: String,
    pub state: State,
    /// Custom denial reason carried by a `{ "action": "deny", "reason": ... }` entry.
    pub reason: Option<String>,
    pub layer: Layer,
}

impl Rule {
    pub fn new(surface: impl Into<String>, pattern: impl Into<String>, state: State) -> Self {
        Self {
            surface: surface.into(),
            pattern: pattern.into(),
            state,
            reason: None,
            layer: Layer::Config,
        }
    }

    pub fn layer(mut self, layer: Layer) -> Self {
        self.layer = layer;
        self
    }

    /// The synthetic rule a session approval records.
    pub fn session(surface: impl Into<String>, pattern: impl Into<String>) -> Self {
        Self {
            surface: surface.into(),
            pattern: pattern.into(),
            state: State::Allow,
            reason: None,
            layer: Layer::Session,
        }
    }
}

pub type Ruleset = Vec<Rule>;

/// The execution context of a bash command nested inside a substitution or
/// subshell; absent for current-shell (top-level) commands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BashContext {
    CommandSubstitution,
    ProcessSubstitution,
    Subshell,
}

/// Why an indirection wrapper's floor did not apply after all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Floor {
    /// The wrapped command is a proven pure reader, so its direction is known
    /// whatever it is fed.
    CoreReader,
    /// Every wrapper layer only changes *how* the visible inner command runs.
    ExecutionModifier,
}

/// One gate's decision: the result of evaluating one surface for one tool call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    /// The tool the gate ran for (`bash`, `read`, ...).
    pub tool: String,
    pub state: State,
    /// The deciding surface - a directional member when the direction was proved.
    pub surface: String,
    /// The matched config or session pattern; absent for a synthesized default.
    pub pattern: Option<String>,
    /// The rule as shown to the user: `bash: printf *`, or `*` for the default.
    pub rule: String,
    pub reason: Option<String>,
    /// The display value the decision was made against (a path, a target).
    pub value: Option<String>,
    /// The bash command unit (or whole command) the decision was made against.
    pub command: Option<String>,
    /// Set when the winning bash unit came from a substitution or subshell.
    pub context: Option<BashContext>,
    /// The command a wrapper unit actually runs, when it differs from the unit text.
    pub executed_unit: Option<String>,
    /// Set when a wrapper's floor was lifted, naming why.
    pub floor: Option<Floor>,
    /// True when a session approval must cover this exact request only, because
    /// no general pattern describes what was approved.
    pub request_only: bool,
}

impl Check {
    /// A check from a matched rule, with the surface-level display formatting.
    pub fn from_rule(tool: &str, surface: &str, rule: &Rule, value: Option<String>) -> Self {
        let (display, pattern) = if rule.layer.is_explicit() {
            (
                format!("{surface}: {}", rule.pattern),
                Some(rule.pattern.clone()),
            )
        } else {
            ("*".to_string(), None)
        };
        Self {
            tool: tool.to_string(),
            state: rule.state,
            surface: surface.to_string(),
            pattern,
            rule: display,
            reason: rule.reason.clone(),
            value,
            command: None,
            context: None,
            executed_unit: None,
            floor: None,
            request_only: false,
        }
    }

    /// A synthetic ask no config pattern describes (an opaque wrapper, or a
    /// subtree the parser could not resolve). Only the exact request can be
    /// approved, so a session grant never widens it.
    pub fn synthetic(tool: &str, surface: &str, sentinel: &str) -> Self {
        Self {
            tool: tool.to_string(),
            state: State::Ask,
            surface: surface.to_string(),
            pattern: None,
            rule: format!("{surface}: {sentinel}"),
            reason: None,
            value: None,
            command: None,
            context: None,
            executed_unit: None,
            floor: None,
            request_only: true,
        }
    }

    pub fn with_command(mut self, command: Option<String>) -> Self {
        self.command = command;
        self
    }

    /// The value a session approval must record when no pattern describes the
    /// decision: the command for bash, otherwise the display value.
    pub fn approval_value(&self) -> String {
        self.command
            .clone()
            .or_else(|| self.value.clone())
            .unwrap_or_else(|| "*".to_string())
    }
}

/// The most restrictive check (deny > ask > allow), first-wins on ties.
pub fn most_restrictive(checks: impl IntoIterator<Item = Check>) -> Option<Check> {
    checks.into_iter().reduce(|worst, check| {
        if check.state > worst.state {
            check
        } else {
            worst
        }
    })
}

/// Order gates so a denial runs first without reordering the rest.
///
/// A stable partition: a denial is always the gate the caller reports or bails
/// on, and two denying gates keep their relative order.
pub fn order_deny_first(checks: Vec<Check>) -> Vec<Check> {
    if !checks.iter().any(|check| check.state == State::Deny) {
        return checks;
    }
    let (denying, rest): (Vec<Check>, Vec<Check>) = checks
        .into_iter()
        .partition(|check| check.state == State::Deny);
    denying.into_iter().chain(rest).collect()
}

/// Scan the ruleset from the end and return the last matching rule, or a
/// synthesized `ask` when nothing matches.
pub fn evaluate(surface: &str, value: &str, rules: &[Rule], home: &Path) -> Rule {
    if let Some(rule) = rules
        .iter()
        .rev()
        .find(|rule| rule_matches(rule, surface, value, home))
    {
        return rule.clone();
    }
    Rule {
        surface: surface.to_string(),
        pattern: value.to_string(),
        state: State::Ask,
        reason: None,
        layer: Layer::Default,
    }
}

/// Evaluate one access through several alternative names, preserving rule
/// ordering across the whole set: the last rule matching **any** value wins and
/// the reported value is the first one that rule matches.
pub fn evaluate_any_value(
    surface: &str,
    values: &[String],
    rules: &[Rule],
    home: &Path,
) -> (Rule, String) {
    let fallback = values.first().cloned().unwrap_or_else(|| "*".to_string());
    if let Some(rule) = rules.iter().rev().find(|rule| {
        values
            .iter()
            .any(|value| rule_matches(rule, surface, value, home))
    }) {
        let value = values
            .iter()
            .find(|value| rule_matches(rule, surface, value, home))
            .cloned()
            .unwrap_or_else(|| fallback.clone());
        return (rule.clone(), value);
    }
    let rule = evaluate(surface, &fallback, rules, home);
    (rule, fallback)
}

fn rule_matches(rule: &Rule, surface: &str, value: &str, home: &Path) -> bool {
    pattern_matches(&rule.surface, surface, home) && pattern_matches(&rule.pattern, value, home)
}

/// Expand a leading `~`, `$HOME`, or `${HOME}` on a **pattern**. Values are
/// spelled by the producer that knows what home means there, so only the
/// pattern side is expanded here.
pub fn expand_home(pattern: &str, home: &Path) -> String {
    let home = home.to_string_lossy();
    for prefix in ["${HOME}", "$HOME"] {
        if pattern == prefix {
            return home.into_owned();
        }
        if let Some(rest) = pattern.strip_prefix(&format!("{prefix}/")) {
            return Path::new(home.as_ref())
                .join(rest)
                .to_string_lossy()
                .into_owned();
        }
    }
    if pattern == "~" {
        return home.into_owned();
    }
    if let Some(rest) = pattern.strip_prefix("~/") {
        return Path::new(home.as_ref())
            .join(rest)
            .to_string_lossy()
            .into_owned();
    }
    pattern.to_string()
}

/// Wildcard match: `*` matches any run of characters, `?` exactly one.
///
/// A pattern ending in `" *"` also matches the bare prefix, so `git *` matches
/// `git` as well as `git status` - the same trailing-argument rule
/// pi-permission-system applies.
pub fn pattern_matches(pattern: &str, value: &str, home: &Path) -> bool {
    let expanded = expand_home(pattern, home);
    let pattern: Vec<char> = expanded.chars().collect();
    let value: Vec<char> = value.chars().collect();
    if glob(&pattern, &value) {
        return true;
    }
    if pattern.len() >= 2 && pattern[pattern.len() - 2] == ' ' && pattern[pattern.len() - 1] == '*'
    {
        return glob(&pattern[..pattern.len() - 2], &value);
    }
    false
}

/// Iterative wildcard match with backtracking on the last `*`.
fn glob(pattern: &[char], value: &[char]) -> bool {
    let (mut p, mut v) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while v < value.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == value[v]) {
            p += 1;
            v += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            mark = v;
            p += 1;
        } else if let Some(index) = star {
            p = index + 1;
            mark += 1;
            v = mark;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|character| *character == '*')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn home() -> PathBuf {
        PathBuf::from("/home/test")
    }

    #[test]
    fn last_rule_wins_and_stars_cross_directories() {
        assert!(pattern_matches("*.env", "a/b/.env", &home()));
        assert!(pattern_matches("git diff *", "git diff", &home()));
        assert!(pattern_matches("git diff *", "git diff --stat", &home()));
        assert!(!pattern_matches("git diff *", "git difftool", &home()));
        assert!(pattern_matches(
            "~/notes/*",
            "/home/test/notes/a.md",
            &home()
        ));
        assert!(pattern_matches(
            "${HOME}/notes",
            "/home/test/notes",
            &home()
        ));
        let rules = vec![
            Rule::new("read", "*", State::Allow),
            Rule::new("read", "*.env", State::Deny),
            Rule::new("read", "*.env.example", State::Allow),
        ];
        assert_eq!(
            evaluate("read", "a/.env", &rules, &home()).state,
            State::Deny
        );
        assert_eq!(
            evaluate("read", "a/.env.example", &rules, &home()).state,
            State::Allow
        );
    }

    #[test]
    fn any_value_preserves_rule_order_across_candidates() {
        let rules = vec![
            Rule::new("*", "*", State::Allow),
            Rule::new("mcp", "github:search", State::Deny),
        ];
        let values = vec![
            "github_search".to_string(),
            "github:search".to_string(),
            "github".to_string(),
        ];
        let (rule, value) = evaluate_any_value("mcp", &values, &rules, &home());
        assert_eq!(rule.state, State::Deny);
        assert_eq!(value, "github:search");
    }

    #[test]
    fn most_restrictive_and_deny_first_ordering() {
        let allow = Check::from_rule("read", "read", &Rule::new("read", "*", State::Allow), None);
        let ask = Check::from_rule("bash", "bash", &Rule::new("bash", "*", State::Ask), None);
        let deny = Check::from_rule(
            "bash",
            "bash",
            &Rule::new("bash", "rm *", State::Deny),
            None,
        );
        assert_eq!(
            most_restrictive(vec![allow.clone(), ask.clone(), deny.clone()])
                .unwrap()
                .state,
            State::Deny
        );
        let ordered = order_deny_first(vec![allow, ask, deny]);
        assert_eq!(ordered[0].state, State::Deny);
        assert_eq!(ordered[1].state, State::Allow);
        assert_eq!(ordered[2].state, State::Ask);
    }
}
