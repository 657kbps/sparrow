//! Pure permission evaluation: rules, rulesets, and most-restrictive resolution.
//!
//! Every config entry, session approval, and synthesized default normalizes
//! into one flat `Rule` list, and `evaluate`
//! scans that list from the end so the last matching rule wins.

use std::path::{Component, Path};

use super::path::{AccessPath, inside};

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
    /// An exact approved path, whose filename must not be interpreted as a glob.
    pub literal_path: bool,
    /// A request-derived PowerShell approval; '*' and '?' are command text,
    /// never policy wildcards (for example, the '*' in `*>$null`).
    pub literal_command: bool,
    /// Exact session path approvals distinguish file reads/writes from directory
    /// discovery. Replacing an approved file with a directory must not grant a listing.
    pub directory_path: bool,
}

impl Rule {
    pub fn new(surface: impl Into<String>, pattern: impl Into<String>, state: State) -> Self {
        Self {
            surface: surface.into(),
            pattern: pattern.into(),
            state,
            reason: None,
            layer: Layer::Config,
            literal_path: false,
            literal_command: false,
            directory_path: false,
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
            literal_path: false,
            literal_command: false,
            directory_path: false,
        }
    }

    pub fn session_pwsh_command(command: impl Into<String>) -> Self {
        let mut rule = Self::session("pwsh", command);
        rule.literal_command = true;
        rule
    }

    pub fn session_path(surface: impl Into<String>, path: impl Into<String>) -> Self {
        let mut rule = Self::session(surface, path);
        rule.literal_path = true;
        rule.directory_path =
            std::fs::metadata(&rule.pattern).is_ok_and(|metadata| metadata.is_dir());
        rule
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
    /// Resolved path for a narrow session approval, independent of display tokens.
    pub approval_path: Option<String>,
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
            approval_path: None,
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
            approval_path: None,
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
/// synthesized `ask` when nothing matches. A literal value has no confirmed
/// filesystem type, so directory-root grants are disabled here.
pub fn evaluate(surface: &str, value: &str, rules: &[Rule], home: &Path) -> Rule {
    if let Some(rule) = rules
        .iter()
        .rev()
        .find(|rule| rule_matches(rule, surface, value, home, false))
    {
        return rule.clone();
    }
    Rule {
        surface: surface.to_string(),
        pattern: value.to_string(),
        state: State::Ask,
        reason: None,
        layer: Layer::Default,
        literal_path: false,
        literal_command: false,
        directory_path: false,
    }
}

/// Evaluate one access through several alternative names, preserving rule
/// ordering across the whole set: the last rule matching **any** value wins and
/// the reported value is the first one that rule matches.
/// Directory-root grants require a confirmed directory target; aliases
/// alone cannot establish its filesystem type.
pub fn evaluate_any_value(
    surface: &str,
    values: &[String],
    rules: &[Rule],
    home: &Path,
    target_is_directory: bool,
) -> (Rule, String) {
    for rule in rules.iter().rev() {
        if let Some(value) = values
            .iter()
            .find(|value| rule_matches(rule, surface, value, home, target_is_directory))
        {
            return (rule.clone(), value.clone());
        }
    }
    let fallback = values.first().cloned().unwrap_or_else(|| "*".to_string());
    (evaluate(surface, &fallback, &[], home), fallback)
}

/// Literal config directories cover themselves and immediate files, not
/// subdirectories. Resolve them on each decision so type changes and symlink
/// retargeting invalidate grants. Session approvals remain exact requests.
pub fn evaluate_path(
    surface: &str,
    access: &AccessPath,
    rules: &[Rule],
    cwd: &Path,
    home: &Path,
    file_only: bool,
) -> (Rule, String) {
    let target_is_directory = access.is_directory();
    for rule in rules.iter().rev() {
        if rule.layer == Layer::Config
            && is_path_surface(surface)
            && pattern_matches(&rule.surface, surface, home)
            && !rule.pattern.is_empty()
            && !rule.pattern.contains(['*', '?'])
        {
            let directory = AccessPath::for_path(&rule.pattern, cwd, None, home);
            if directory.is_directory() {
                if directory_file_matches(rule.state, access, &directory, file_only) {
                    return (rule.clone(), access.lexical().to_string());
                }
                // A lexical alias alone must not bypass the directory's type
                // and location checks, even when it matches the literal rule.
                continue;
            }
        }
        if let Some(value) = access
            .values()
            .iter()
            .find(|value| rule_matches(rule, surface, value, home, target_is_directory))
        {
            return (rule.clone(), value.clone());
        }
    }
    evaluate_any_value(surface, access.values(), &[], home, target_is_directory)
}

/// Containment on whole segments, limited to the directory and one child.
fn is_directory_entry(target: &str, directory: &str) -> bool {
    inside(target, Path::new(directory))
        && Path::new(target).components().count() <= Path::new(directory).components().count() + 1
}

fn directory_file_matches(
    state: State,
    access: &AccessPath,
    directory: &AccessPath,
    file_only: bool,
) -> bool {
    let target = Path::new(access.boundary());
    if access.boundary().is_empty()
        || target
            .components()
            .any(|component| component == Component::ParentDir)
    {
        // Uncertain resolution never grants access. Keep restrictions on a
        // lexical immediate target instead of silently falling back to allow.
        return state != State::Allow
            && (is_directory_entry(access.lexical(), directory.lexical())
                || is_directory_entry(access.lexical(), directory.boundary()));
    }
    if !is_directory_entry(access.boundary(), directory.boundary()) {
        return false;
    }
    if target.components().count() == Path::new(directory.boundary()).components().count() {
        return true;
    }
    match std::fs::metadata(target) {
        Ok(metadata) => metadata.is_file(),
        // Only file tools and proven file redirections can establish that a
        // missing immediate child will be a file rather than a new directory.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            file_only || state != State::Allow
        }
        Err(_) => state != State::Allow,
    }
}

fn rule_matches(
    rule: &Rule,
    surface: &str,
    value: &str,
    home: &Path,
    target_is_directory: bool,
) -> bool {
    let is_pwsh_surface = surface.eq_ignore_ascii_case("pwsh");
    let surface_matches = pattern_matches(&rule.surface, surface, home)
        || (is_pwsh_surface && rule.surface.eq_ignore_ascii_case("pwsh"));
    if !surface_matches {
        return false;
    }
    if rule.literal_path {
        return is_path_surface(surface)
            && rule.directory_path == target_is_directory
            && literal_path_matches(&rule.pattern, value, home);
    }
    if rule.literal_command {
        return is_pwsh_surface && rule.pattern == value;
    }
    if is_pwsh_surface {
        if rule.state == State::Allow {
            pattern_matches_pwsh_allow(&rule.pattern, value, home)
        } else {
            // Keep existing asks and denials conservative: cmdlet parameter
            // names are case-insensitive even though native arguments are not.
            pattern_matches_case_insensitive(&rule.pattern, value, home)
        }
    } else if is_path_matching(surface, &rule.surface) {
        pattern_matches_path(&rule.pattern, value, home)
            || (target_is_directory
                && is_path_surface(surface)
                && rule.state == State::Allow
                && pattern_matches_path_dir_root(&rule.pattern, value, home))
    } else {
        pattern_matches(&rule.pattern, value, home)
    }
}

/// Strip Windows verbatim drive (`\\?\C:`) or UNC (`\\?\UNC\server\share`) prefix.
#[cfg(windows)]
pub fn strip_verbatim_prefix(path: &str) -> std::borrow::Cow<'_, str> {
    let after_prefix = if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest
    } else if let Some(rest) = path.strip_prefix(r"\??\") {
        rest
    } else {
        return std::borrow::Cow::Borrowed(path);
    };

    if after_prefix.get(..4).is_some_and(|prefix| {
        prefix.eq_ignore_ascii_case("UNC\\") || prefix.eq_ignore_ascii_case("UNC/")
    }) {
        return std::borrow::Cow::Owned(format!(r"\\{}", &after_prefix[4..]));
    }

    let mut chars = after_prefix.chars();
    if let (Some(drive), Some(':')) = (chars.next(), chars.next())
        && drive.is_ascii_alphabetic()
    {
        let next_char = chars.next();
        if next_char.is_none() || next_char == Some('\\') || next_char == Some('/') {
            return std::borrow::Cow::Borrowed(after_prefix);
        }
    }

    std::borrow::Cow::Borrowed(path)
}

/// Whether a surface is a path permission surface.
pub fn is_path_surface(surface: &str) -> bool {
    matches!(
        surface,
        "read" | "write" | "edit" | "path" | "external" | "external_directory"
    ) || surface.starts_with("path_")
        || surface.starts_with("external_")
}

fn is_path_matching(surface: &str, rule_surface: &str) -> bool {
    if surface == "bash" || surface.eq_ignore_ascii_case("pwsh") || surface == "mcp" {
        return false;
    }
    if rule_surface == "bash" || rule_surface.eq_ignore_ascii_case("pwsh") || rule_surface == "mcp"
    {
        return false;
    }
    is_path_surface(surface) || is_path_surface(rule_surface)
}

/// Match the directory root of a path wildcard pattern ending in `/*`.
///
/// A path allow pattern like `this/is/example/path/*` matches `this/is/example/path`
/// or `this/is/example/path/`. Sibling paths like `this/is/example/path-other`
/// do not match.
fn pattern_matches_path_dir_root(pattern: &str, value: &str, home: &Path) -> bool {
    let expanded = expand_home(pattern, home);

    #[cfg(windows)]
    {
        let p_stripped = strip_verbatim_prefix(&expanded);
        let v_stripped = strip_verbatim_prefix(value);
        let p_norm = p_stripped.replace('\\', "/");
        let v_norm = v_stripped.replace('\\', "/");

        let p_lower = p_norm.to_ascii_lowercase();
        let v_lower = v_norm.to_ascii_lowercase();

        let Some(root) = p_lower.strip_suffix("/*") else {
            return false;
        };
        let pattern_root = if root.is_empty() {
            "/"
        } else {
            root.trim_end_matches('/')
        };

        let value_trimmed = v_lower.trim_end_matches('/');
        let v_target = if value_trimmed.is_empty() && v_lower.starts_with('/') {
            "/"
        } else {
            value_trimmed
        };

        let p_chars: Vec<char> = pattern_root.chars().collect();
        let v_chars: Vec<char> = v_target.chars().collect();
        glob(&p_chars, &v_chars)
    }

    #[cfg(not(windows))]
    {
        let Some(root) = expanded.strip_suffix("/*") else {
            return false;
        };
        let pattern_root = if root.is_empty() {
            "/"
        } else {
            root.trim_end_matches('/')
        };

        let value_trimmed = value.trim_end_matches('/');
        let v_target = if value_trimmed.is_empty() && value.starts_with('/') {
            "/"
        } else {
            value_trimmed
        };

        let p_chars: Vec<char> = pattern_root.chars().collect();
        let v_chars: Vec<char> = v_target.chars().collect();
        glob(&p_chars, &v_chars)
    }
}

fn literal_path_matches(pattern: &str, value: &str, home: &Path) -> bool {
    let expanded = expand_home(pattern, home);
    #[cfg(windows)]
    {
        strip_verbatim_prefix(&expanded)
            .replace('\\', "/")
            .eq_ignore_ascii_case(&strip_verbatim_prefix(value).replace('\\', "/"))
    }
    #[cfg(not(windows))]
    {
        expanded == value
    }
}

/// Path permission glob match: handles native/forward separators and Windows casing on Windows,
/// preserving native Unix path semantics exactly on non-Windows.
pub fn pattern_matches_path(pattern: &str, value: &str, home: &Path) -> bool {
    let expanded = expand_home(pattern, home);

    #[cfg(windows)]
    {
        let p_stripped = strip_verbatim_prefix(&expanded);
        let v_stripped = strip_verbatim_prefix(value);
        let p_norm = p_stripped.replace('\\', "/");
        let v_norm = v_stripped.replace('\\', "/");

        // Unicode lowercasing can expand one character into several and alias
        // distinct NTFS names. Match ASCII casing conservatively, as containment does.
        let p_chars: Vec<char> = p_norm.to_ascii_lowercase().chars().collect();
        let v_chars: Vec<char> = v_norm.to_ascii_lowercase().chars().collect();

        if glob(&p_chars, &v_chars) {
            return true;
        }
        if p_chars.len() >= 2
            && p_chars[p_chars.len() - 2] == ' '
            && p_chars[p_chars.len() - 1] == '*'
        {
            return glob(&p_chars[..p_chars.len() - 2], &v_chars);
        }
        false
    }

    #[cfg(not(windows))]
    {
        pattern_matches(&expanded, value, home)
    }
}

/// Expand a leading `~`, `~/`, `~\`, `$HOME`, or `${HOME}` on a **pattern**.
/// Preserves forward slash expansion for command patterns; Windows filesystem
/// normalization is handled separately in path matching. Values are spelled
/// by the producer that knows what home means there, so only the pattern side
/// is expanded here.
pub fn expand_home(pattern: &str, home: &Path) -> String {
    let home_str = home.to_string_lossy();
    #[cfg(windows)]
    let home_trimmed = home_str.trim_end_matches(['/', '\\']);
    #[cfg(not(windows))]
    let home_trimmed = home_str.trim_end_matches('/');
    for prefix in ["${HOME}", "$HOME", "~"] {
        if pattern == prefix {
            return home_str.into_owned();
        }
        if let Some(rest) = pattern.strip_prefix(prefix) {
            if let Some(relative) = rest.strip_prefix('/') {
                return format!("{home_trimmed}/{relative}");
            }
            #[cfg(windows)]
            if let Some(relative) = rest.strip_prefix('\\') {
                return format!("{home_trimmed}\\{relative}");
            }
        }
    }
    pattern.to_string()
}

/// Wildcard match: `*` matches any run of characters, `?` exactly one.
///
/// A pattern ending in `" *"` also matches the bare prefix, so `git *` matches
/// `git` as well as `git status`.
pub fn pattern_matches(pattern: &str, value: &str, home: &Path) -> bool {
    pattern_matches_case(pattern, value, home, true)
}

/// Case-insensitive wildcard match for conservative PowerShell asks and denials.
pub fn pattern_matches_case_insensitive(pattern: &str, value: &str, home: &Path) -> bool {
    pattern_matches_case(pattern, value, home, false)
}

/// PowerShell command lookup ignores case, but native flags and literal values
/// may not. An allow must never fold its argument suffix into a broader grant.
fn pattern_matches_pwsh_allow(pattern: &str, value: &str, home: &Path) -> bool {
    fn command_chars(text: &str) -> Vec<char> {
        let end = text.find(char::is_whitespace).unwrap_or(text.len());
        text[..end]
            .to_lowercase()
            .chars()
            .chain(text[end..].chars())
            .collect()
    }
    let p_chars = command_chars(&expand_home(pattern, home));
    let v_chars = command_chars(value);
    glob_pattern(&p_chars, &v_chars)
}

fn pattern_matches_case(pattern: &str, value: &str, home: &Path, case_sensitive: bool) -> bool {
    let expanded = expand_home(pattern, home);
    let (p_chars, v_chars): (Vec<char>, Vec<char>) = if case_sensitive {
        (expanded.chars().collect(), value.chars().collect())
    } else {
        (
            expanded.to_lowercase().chars().collect(),
            value.to_lowercase().chars().collect(),
        )
    };
    glob_pattern(&p_chars, &v_chars)
}

fn glob_pattern(pattern: &[char], value: &[char]) -> bool {
    if glob(pattern, value) {
        return true;
    }
    if pattern.len() >= 2 && pattern[pattern.len() - 2] == ' ' && pattern[pattern.len() - 1] == '*'
    {
        return glob(&pattern[..pattern.len() - 2], value);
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
        let (rule, value) = evaluate_any_value("mcp", &values, &rules, &home(), false);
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

    #[test]
    fn request_derived_pwsh_rules_match_literal_command_bytes() {
        let command = "git branch 'literal*?' *>$null";
        let rules = [
            Rule::new("*", "*", State::Ask),
            Rule::session_pwsh_command(command),
        ];
        assert_eq!(
            evaluate("pwsh", command, &rules, &home()).state,
            State::Allow
        );
        for changed in [
            "git branch 'literal*?' -D important *>$null",
            "git branch 'literal123' *>$null",
            "git branch 'literal*?' 2>$null",
            "GIT branch 'literal*?' *>$null",
        ] {
            assert_eq!(
                evaluate("pwsh", changed, &rules, &home()).state,
                State::Ask,
                "{changed}"
            );
        }
        assert_eq!(evaluate("bash", command, &rules, &home()).state, State::Ask);
        assert_eq!(evaluate("read", command, &rules, &home()).state, State::Ask);
    }

    #[test]
    fn pwsh_case_insensitive_matching() {
        assert!(pattern_matches_case_insensitive(
            "Remove-Item *",
            "remove-item file.txt",
            &home()
        ));
        assert!(pattern_matches_case_insensitive(
            "remove-item *",
            "REMOVE-ITEM file.txt",
            &home()
        ));
        assert!(pattern_matches_case_insensitive(
            "git status",
            "GIT STATUS",
            &home()
        ));
        let rules = vec![
            Rule::new("*", "*", State::Ask),
            Rule::new("pwsh", "Remove-Item *", State::Deny),
            Rule::new("pwsh", "Get-ChildItem *", State::Allow),
        ];
        assert_eq!(
            evaluate("pwsh", "remove-item foo", &rules, &home()).state,
            State::Deny
        );
        assert_eq!(
            evaluate("pwsh", "REMOVE-ITEM foo", &rules, &home()).state,
            State::Deny
        );
        assert_eq!(
            evaluate("pwsh", "get-childitem C:\\", &rules, &home()).state,
            State::Allow
        );
    }

    #[test]
    fn pwsh_allows_preserve_argument_case_for_config_and_session_rules() {
        for allow in [
            Rule::new("pwsh", "git branch -d *", State::Allow),
            Rule::session("pwsh", "git branch -d *"),
        ] {
            let rules = [Rule::new("pwsh", "*", State::Ask), allow];
            for (command, expected) in [
                ("git branch -d topic", State::Allow),
                ("GIT branch -d topic", State::Allow),
                ("git branch -D topic", State::Ask),
                ("git BRANCH -d topic", State::Ask),
            ] {
                assert_eq!(
                    evaluate("pwsh", command, &rules, &home()).state,
                    expected,
                    "{command}"
                );
            }
        }
        let rules = [
            Rule::new("pwsh", "*", State::Ask),
            Rule::new("pwsh", "Get-Content Public.txt", State::Allow),
        ];
        assert_eq!(
            evaluate("pwsh", "get-content Public.txt", &rules, &home()).state,
            State::Allow
        );
        assert_eq!(
            evaluate("pwsh", "get-content public.txt", &rules, &home()).state,
            State::Ask
        );
    }

    #[test]
    fn pwsh_non_allow_rules_keep_conservative_case_insensitive_matching() {
        for state in [State::Ask, State::Deny] {
            let rules = [
                Rule::new("pwsh", "*", State::Allow),
                Rule::new("pwsh", "Remove-Item -Recurse *", state),
            ];
            assert_eq!(
                evaluate("pwsh", "REMOVE-ITEM -recurse private", &rules, &home()).state,
                state
            );
        }
    }

    #[test]
    fn pwsh_rules_do_not_affect_read_or_bash_surfaces() {
        let rules = vec![
            Rule::new("*", "*", State::Allow),
            Rule::new("pwsh", "*", State::Ask),
            Rule::new("pwsh", "git status", State::Deny),
        ];
        // Read surface should remain Allow from '*' rule, not affected by pwsh rules
        assert_eq!(
            evaluate("read", "some/file.txt", &rules, &home()).state,
            State::Allow
        );
        // Bash surface should remain Allow from '*' rule, not affected by pwsh rules
        assert_eq!(
            evaluate("bash", "git status", &rules, &home()).state,
            State::Allow
        );
        // Pwsh surface is affected by pwsh rules
        assert_eq!(
            evaluate("pwsh", "git status", &rules, &home()).state,
            State::Deny
        );
        assert_eq!(
            evaluate("pwsh", "cargo check", &rules, &home()).state,
            State::Ask
        );
    }

    #[cfg(windows)]
    #[test]
    fn expand_home_windows_native_separators() {
        let win_home = PathBuf::from(r"C:\Users\test");
        assert_eq!(
            expand_home(r"~\notes\*.md", &win_home),
            r"C:\Users\test\notes\*.md"
        );
        assert_eq!(
            expand_home("~/notes/*.md", &win_home),
            r"C:\Users\test/notes/*.md"
        );
        assert_eq!(
            expand_home(r"$HOME\notes\*.md", &win_home),
            r"C:\Users\test\notes\*.md"
        );
        assert_eq!(
            expand_home("${HOME}/notes/*.md", &win_home),
            r"C:\Users\test/notes/*.md"
        );
        assert_eq!(expand_home("~", &win_home), r"C:\Users\test");
    }

    #[cfg(windows)]
    #[test]
    fn path_surface_separator_and_casing_portability() {
        let win_home = PathBuf::from(r"C:\Users\test");
        assert!(pattern_matches_path(
            "~/notes/*.md",
            r"C:\Users\test\notes\a.md",
            &win_home
        ));
        assert!(pattern_matches_path(
            r"~\notes\*.md",
            "C:/Users/test/notes/a.md",
            &win_home
        ));
        // Native/forward separator matching on path surfaces
        assert!(pattern_matches_path(
            "C:/project/*.rs",
            r"C:\project\main.rs",
            &home()
        ));
        assert!(pattern_matches_path(
            r"C:\project\*.rs",
            "C:/project/main.rs",
            &home()
        ));
        // Verbatim prefix matching on path surfaces
        assert!(pattern_matches_path(
            "C:/project/*",
            r"\\?\C:\project\main.rs",
            &home()
        ));
        assert!(pattern_matches_path(
            r"\\?\C:\project\*",
            "C:/project/main.rs",
            &home()
        ));
        // UNC prefix matching on path surfaces
        assert!(pattern_matches_path(
            r"\\server\share\*",
            r"\\?\UNC\server\share\doc.txt",
            &home()
        ));
        assert!(pattern_matches_path(
            r"//server/share/*",
            r"\\server\share\doc.txt",
            &home()
        ));
        // Windows drive casing
        assert!(pattern_matches_path(
            "c:/PROJECT/*.rs",
            r"C:\project\main.rs",
            &home()
        ));

        // Evaluate across path surfaces with ruleset
        let rules = vec![
            Rule::new("read", "*", State::Allow),
            Rule::new("read", "C:/project/*.secret", State::Deny),
            Rule::new("write", r"C:\project\*.log", State::Allow),
            Rule::new("path_write", "C:/project/sensitive/*", State::Deny),
            Rule::new("external_read", r"\\server\share\*", State::Deny),
        ];
        assert_eq!(
            evaluate("read", r"C:\project\file.secret", &rules, &home()).state,
            State::Deny
        );
        assert_eq!(
            evaluate("read", r"\\?\C:\project\file.secret", &rules, &home()).state,
            State::Deny
        );
        assert_eq!(
            evaluate("read", r"c:\PROJECT\file.secret", &rules, &home()).state,
            State::Deny
        );
        assert_eq!(
            evaluate("write", "C:/project/test.log", &rules, &home()).state,
            State::Allow
        );
        assert_eq!(
            evaluate(
                "path_write",
                r"\\?\C:\project\sensitive\key",
                &rules,
                &home()
            )
            .state,
            State::Deny
        );
        assert_eq!(
            evaluate(
                "external_read",
                r"\\?\UNC\server\share\data.csv",
                &rules,
                &home()
            )
            .state,
            State::Deny
        );
    }

    #[test]
    fn bash_and_mcp_command_pattern_semantics_preserved() {
        let rules = vec![
            Rule::new("bash", "git *", State::Allow),
            Rule::new("bash", "rm a/b", State::Deny),
            Rule::new("mcp", "github:search", State::Deny),
            Rule::new("pwsh", "git status", State::Deny),
        ];
        // Bash surface does NOT normalize separators in command patterns
        assert_eq!(
            evaluate("bash", r"rm a\b", &rules, &home()).state,
            State::Ask
        );
        assert_eq!(
            evaluate("bash", "rm a/b", &rules, &home()).state,
            State::Deny
        );
        // Bash surface remains case-sensitive
        assert_eq!(
            evaluate("bash", "GIT status", &rules, &home()).state,
            State::Ask
        );
        assert_eq!(
            evaluate("bash", "git status", &rules, &home()).state,
            State::Allow
        );
        // MCP surface remains case-sensitive
        assert_eq!(
            evaluate("mcp", "GITHUB:SEARCH", &rules, &home()).state,
            State::Ask
        );
        assert_eq!(
            evaluate("mcp", "github:search", &rules, &home()).state,
            State::Deny
        );
        // pwsh surface remains case-insensitive
        assert_eq!(
            evaluate("pwsh", "GIT STATUS", &rules, &home()).state,
            State::Deny
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_paths_preserve_literal_backslashes_and_case() {
        let home = Path::new("/home/user\\");
        assert_eq!(expand_home("~/notes", home), "/home/user\\/notes");
        assert!(pattern_matches_path("~/notes", "/home/user\\/notes", home));
        assert!(!pattern_matches_path("~/notes", "/home/user/notes", home));
        assert!(!pattern_matches_path("/HOME/*", "/home/file", home));
        assert!(!pattern_matches_path(r"/home/a\b", "/home/a/b", home));
    }

    fn evaluate_directory(surface: &str, value: &str, rules: &[Rule], home: &Path) -> Rule {
        evaluate_any_value(surface, &[value.to_string()], rules, home, true).0
    }

    #[test]
    fn path_wildcard_allow_matches_directory_root_for_reads_and_denies_siblings() {
        let rules = vec![
            Rule::new("read", "*", State::Ask),
            Rule::new("read", "this/is/example/path/*", State::Allow),
            Rule::new("path_read", "~/notes/*", State::Allow),
            Rule::new("external_read", "/var/log/*", State::Allow),
        ];

        // Exact directory root matches for read surfaces
        assert_eq!(
            evaluate_directory("read", "this/is/example/path", &rules, &home()).state,
            State::Allow
        );
        assert_eq!(
            evaluate_directory("read", "this/is/example/path/", &rules, &home()).state,
            State::Allow
        );
        assert_eq!(
            evaluate("read", "this/is/example/path/child.txt", &rules, &home()).state,
            State::Allow
        );

        // Home-expanded directory root matches
        assert_eq!(
            evaluate_directory("path_read", "/home/test/notes", &rules, &home()).state,
            State::Allow
        );
        assert_eq!(
            evaluate_directory("path_read", "/home/test/notes/", &rules, &home()).state,
            State::Allow
        );

        // External read directory root matches
        assert_eq!(
            evaluate_directory("external_read", "/var/log", &rules, &home()).state,
            State::Allow
        );

        // Sibling denial: siblings must NOT match directory-root allow
        for sibling in [
            "this/is/example/path-sibling",
            "this/is/example/path_sibling",
            "this/is/example/paths",
            "this/is/example/path.txt",
            "/home/test/notes-private",
            "/home/test/notes_archive",
            "/var/logs",
        ] {
            let surface = if sibling.starts_with("/home") {
                "path_read"
            } else if sibling.starts_with("/var") {
                "external_read"
            } else {
                "read"
            };
            assert_eq!(
                evaluate_directory(surface, sibling, &rules, &home()).state,
                State::Ask,
                "sibling '{sibling}' should not be allowed"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn directory_root_grants_normalize_windows_paths() {
        for (pattern, value) in [
            (r"C:\Reference\*", "c:/reference"),
            ("C:/Reference/*", r"\\?\C:\REFERENCE"),
            (
                r"\\server\share\reference\*",
                r"\\?\UNC\SERVER\SHARE\reference",
            ),
        ] {
            for surface in ["external_read", "external_write"] {
                let rules = vec![Rule::new(surface, pattern, State::Allow)];
                assert_eq!(
                    evaluate_directory(surface, value, &rules, &home()).state,
                    State::Allow
                );
                assert_eq!(
                    evaluate_directory(surface, &format!("{value}-sibling"), &rules, &home()).state,
                    State::Ask
                );
            }
        }
    }

    #[test]
    fn path_wildcard_rule_order_determines_verdict() {
        // Later deny wins over earlier directory-root allow
        let deny_after_allow = vec![
            Rule::new("read", "*", State::Ask),
            Rule::new("read", "this/is/example/path/*", State::Allow),
            Rule::new("read", "this/is/example/path", State::Deny),
        ];
        assert_eq!(
            evaluate_directory("read", "this/is/example/path", &deny_after_allow, &home()).state,
            State::Deny
        );
        // Children of the directory are still allowed by the wildcard
        assert_eq!(
            evaluate(
                "read",
                "this/is/example/path/child.txt",
                &deny_after_allow,
                &home()
            )
            .state,
            State::Allow
        );

        // Later allow wins over earlier deny
        let allow_after_deny = vec![
            Rule::new("read", "*", State::Ask),
            Rule::new("read", "this/is/example/path", State::Deny),
            Rule::new("read", "this/is/example/path/*", State::Allow),
        ];
        assert_eq!(
            evaluate_directory("read", "this/is/example/path", &allow_after_deny, &home()).state,
            State::Allow
        );
    }

    #[test]
    fn path_wildcard_root_grants_require_confirmed_directory_type() {
        for surface in [
            "read",
            "write",
            "edit",
            "path_read",
            "path_write",
            "external_read",
            "external_write",
        ] {
            let rules = vec![Rule::new(surface, "src/*/*", State::Allow)];
            let values = vec!["src/file".to_string()];
            assert_eq!(
                evaluate_any_value(surface, &values, &rules, &home(), false)
                    .0
                    .state,
                State::Ask
            );
            assert_eq!(
                evaluate_any_value(surface, &values, &rules, &home(), true)
                    .0
                    .state,
                State::Allow
            );
        }
    }

    #[test]
    fn path_wildcard_write_grants_match_directory_roots_without_widening_other_rules() {
        for surface in ["write", "edit", "path_write", "external_write"] {
            for pattern in ["/home/test/notes/*", "~/notes/*"] {
                let rules = vec![
                    Rule::new(surface, "*", State::Ask),
                    Rule::new(surface, pattern, State::Allow),
                ];
                for target in ["/home/test/notes", "/home/test/notes/"] {
                    assert_eq!(
                        evaluate_directory(surface, target, &rules, &home()).state,
                        State::Allow,
                        "{surface}: {pattern} should grant {target}"
                    );
                }
                assert_eq!(
                    evaluate(surface, "/home/test/notes/child/file", &rules, &home()).state,
                    State::Allow
                );
                for sibling in ["/home/test/notes-private", "/home/test/notes.txt"] {
                    assert_eq!(
                        evaluate_directory(surface, sibling, &rules, &home()).state,
                        State::Ask
                    );
                }

                // Last matching rule still wins, even for directory-root grants.
                let mut rules = rules;
                rules.push(Rule::new(surface, "/home/test/notes", State::Deny));
                assert_eq!(
                    evaluate_directory(surface, "/home/test/notes", &rules, &home()).state,
                    State::Deny
                );
                rules.push(Rule::new(surface, pattern, State::Allow));
                assert_eq!(
                    evaluate_directory(surface, "/home/test/notes", &rules, &home()).state,
                    State::Allow
                );
            }

            // Only allow rules gain the directory root, not asks or denials.
            for state in [State::Ask, State::Deny] {
                let rules = vec![
                    Rule::new(surface, "*", State::Allow),
                    Rule::new(surface, "notes/*", state),
                ];
                assert_eq!(
                    evaluate_directory(surface, "notes", &rules, &home()).state,
                    State::Allow
                );
            }
        }

        // Non-path surfaces do not gain directory-root matching.
        for surface in ["bash", "pwsh", "mcp"] {
            let rules = vec![Rule::new(surface, "rm/*", State::Allow)];
            assert_eq!(
                evaluate_directory(surface, "rm", &rules, &home()).state,
                State::Ask
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_native_path_rules() {
        assert!(!pattern_matches_path(
            "C:\\Repo\\İ",
            "C:\\Repo\\i\u{0307}",
            &home()
        ));
        let dir = tempfile::tempdir().unwrap();
        let path_str = dir.path().to_string_lossy().into_owned();
        let pattern_forward = format!("{path_str}/*.tmp").replace('\\', "/");
        let rules = vec![
            Rule::new("read", "*", State::Ask),
            Rule::new("read", pattern_forward, State::Allow),
        ];
        let file_path = dir.path().join("test.tmp").to_string_lossy().into_owned();
        assert_eq!(
            evaluate("read", &file_path, &rules, &home()).state,
            State::Allow
        );
    }
}
