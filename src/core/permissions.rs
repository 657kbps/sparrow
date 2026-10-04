use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub action: String,
    pub rule: String,
    pub surface: String,
    pub command: Option<String>,
    pub request_only: bool,
    pub reason: Option<String>,
}
pub fn validate(policy: &Value) -> Result<()> {
    let object = policy.as_object().context("Permission must be an object")?;
    for (surface, rules) in object {
        if let Some(action) = rules.as_str() {
            ensure!(
                ["allow", "ask", "deny"].contains(&action),
                "Invalid permission action"
            );
        } else {
            ensure!(surface != "*", "Permission fallback must be an action");
            for rule in rules
                .as_object()
                .context("Invalid permission rules")?
                .values()
            {
                if let Some(action) = rule.as_str() {
                    ensure!(
                        ["allow", "ask", "deny"].contains(&action),
                        "Invalid permission action"
                    );
                } else {
                    ensure!(
                        rule["action"] == "deny"
                            && rule
                                .as_object()
                                .is_some_and(|o| o.keys().all(|k| k == "action" || k == "reason"))
                            && rule.get("reason").is_none_or(Value::is_string),
                        "Invalid permission denial"
                    );
                }
            }
        }
    }
    Ok(())
}
pub fn matches(pattern: &str, value: &str, home: &Path) -> bool {
    let pattern = expand(pattern, home).to_string_lossy().into_owned();
    let expression = pattern
        .chars()
        .map(|c| match c {
            '*' => ".*".into(),
            '?' => ".".into(),
            c => regex::escape(&c.to_string()),
        })
        .collect::<String>();
    regex::Regex::new(&format!("(?s)^{expression}$")).is_ok_and(|re| re.is_match(value))
        || pattern
            .strip_suffix(" *")
            .is_some_and(|prefix| prefix == value)
}
pub fn check(policy: &Value, surface: &str, values: &[String], home: &Path) -> Check {
    let mut result = Check {
        action: policy["*"].as_str().unwrap_or("ask").into(),
        rule: "*".into(),
        surface: surface.into(),
        command: None,
        request_only: false,
        reason: None,
    };
    match &policy[surface] {
        Value::String(action) => {
            result.action = action.clone();
            result.rule = surface.into();
        }
        Value::Object(rules) => {
            for (pattern, rule) in rules {
                if values.iter().any(|value| matches(pattern, value, home)) {
                    result.action = rule
                        .as_str()
                        .or_else(|| rule["action"].as_str())
                        .unwrap_or("ask")
                        .into();
                    result.rule = format!("{surface}: {pattern}");
                    result.reason = rule["reason"].as_str().map(String::from);
                }
            }
        }
        _ => {}
    }
    result
}
pub fn expand(input: &str, home: &Path) -> PathBuf {
    if input == "~" {
        home.to_owned()
    } else if let Some(relative) = input.strip_prefix("~/") {
        home.join(relative)
    } else {
        PathBuf::from(input)
    }
}
pub fn resolve(input: &str, cwd: &Path, home: &Path) -> PathBuf {
    let file = expand(input.trim_start_matches('@'), home);
    // The filesystem follows symlinks before processing '..'. Keep parent
    // segments intact so permission checks and tool execution resolve the same target.
    if file.is_absolute() {
        file
    } else {
        cwd.join(file)
    }
}
// Resolve missing ancestors and dangling links too, without letting a write escape path policy.
pub fn canonical(path: &Path) -> Result<PathBuf> {
    fn walk(path: &Path, depth: usize) -> Result<PathBuf> {
        ensure!(depth < 64, "Too many symbolic links");
        match std::fs::canonicalize(path) {
            Ok(path) => Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Ok(target) = std::fs::read_link(path) {
                    let next = if target.is_absolute() {
                        target
                    } else {
                        path.parent().context("Missing link parent")?.join(target)
                    };
                    return walk(&next, depth + 1);
                }
                let parent = path.parent().context("Cannot resolve path")?;
                Ok(walk(parent, depth + 1)?.join(path.file_name().context("Missing filename")?))
            }
            Err(e) => Err(e.into()),
        }
    }
    walk(path, 0)
}
pub fn path_checks(
    policy: &Value,
    input: &str,
    cwd: &Path,
    home: &Path,
    direction: Option<&str>,
) -> Result<Vec<Check>> {
    let path = resolve(input, cwd, home);
    let real = canonical(&path)?;
    let values = vec![
        input.into(),
        path.to_string_lossy().into_owned(),
        real.to_string_lossy().into_owned(),
        real.strip_prefix(cwd)
            .unwrap_or(&real)
            .to_string_lossy()
            .into_owned(),
    ];
    let mut checks = vec![];
    for family in ["path", "external_directory"] {
        if family == "external_directory" && path.starts_with(cwd) && real.starts_with(cwd) {
            continue;
        }
        for axis in direction
            .map(|d| vec![d])
            .unwrap_or_else(|| vec!["read", "write"])
        {
            let directional = format!("{family}_{axis}");
            let surface = if policy.get(&directional).is_some() {
                directional.as_str()
            } else {
                family
            };
            if family == "path" && policy.get(surface).is_none() {
                continue;
            }
            checks.push(check(policy, surface, &values, home));
        }
    }
    Ok(checks)
}
pub fn evaluate(
    policy: &Value,
    tool: &str,
    args: &Value,
    cwd: &Path,
    home: &Path,
) -> Result<Vec<Check>> {
    let mut checks = vec![];
    match tool {
        "read" | "write" | "edit" => {
            let input = args["path"].as_str().context("Missing path")?;
            let path = resolve(input, cwd, home);
            let real = canonical(&path)?;
            checks.push(check(
                policy,
                tool,
                &[
                    input.into(),
                    path.to_string_lossy().into_owned(),
                    real.to_string_lossy().into_owned(),
                ],
                home,
            ));
            checks.extend(path_checks(
                policy,
                input,
                cwd,
                home,
                Some(if tool == "read" { "read" } else { "write" }),
            )?);
        }
        "bash" => checks.extend(bash_checks(
            policy,
            args["command"].as_str().context("Missing command")?,
            cwd,
            home,
        )?),
        "mcp" => {
            let action = ["connect", "search", "describe", "tool"]
                .into_iter()
                .find(|field| args.get(*field).is_some())
                .unwrap_or(if args.get("server").is_some() {
                    "list"
                } else {
                    "status"
                });
            let mut values = vec![format!(
                "mcp_{}",
                if action == "tool" { "call" } else { action }
            )];
            if let Some(server) = args["server"].as_str().or_else(|| args["connect"].as_str()) {
                values.push(server.into());
            }
            if let Some(target) = args["tool"].as_str().or_else(|| args["describe"].as_str()) {
                values.push(target.into());
                if let Some((server, name)) = target.split_once(':') {
                    values.extend([server.into(), name.into(), format!("{server}_{name}")]);
                }
                if let Some(server) = args["server"].as_str() {
                    values.extend([format!("{server}:{target}"), format!("{server}_{target}")]);
                }
            }
            checks.push(check(policy, tool, &values, home));
            if let Some(path) = args["args"]["path"].as_str() {
                checks.extend(path_checks(policy, path, cwd, home, None)?);
            }
        }
        _ => checks.push(check(policy, tool, &[args.to_string()], home)),
    }
    Ok(checks)
}
fn dynamic_path(value: &str) -> bool {
    value.contains(['$', '*', '?', '`', '{', '}', '\\', '\'', '"'])
        || Path::new(value)
            .components()
            .any(|c| c == Component::ParentDir)
}
fn bash_checks(policy: &Value, command: &str, cwd: &Path, home: &Path) -> Result<Vec<Check>> {
    ensure!(
        command.len() <= 256 * 1024,
        "Shell command exceeds analysis limit"
    );
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&tree_sitter_bash::LANGUAGE.into())?;
    let tree = parser
        .parse(command, None)
        .context("Cannot parse bash command")?;
    let whole = check(policy, "bash", &[command.into()], home);
    let mut checks = if whole.action == "deny" {
        vec![whole.clone()]
    } else {
        vec![]
    };
    let mut has_command = false;
    // Whole-command allow never overrides a denial on a nested command or file.
    let mut uncertain = tree.root_node().has_error();
    let mut visited = 0;
    let mut nodes = vec![tree.root_node()];
    while let Some(node) = nodes.pop() {
        visited += 1;
        ensure!(visited <= 20000, "Shell command is too complex to analyze");
        let text = node.utf8_text(command.as_bytes()).unwrap_or("");
        match node.kind() {
            "command" => {
                has_command = true;
                let mut current = check(policy, "bash", &[text.into()], home);
                current.command = Some(text.into());
                checks.push(current);
                let name = node
                    .child_by_field_name("name")
                    .map(|n| n.utf8_text(command.as_bytes()).unwrap_or(""))
                    .unwrap_or("");
                // These commands delegate execution or interpret code. Their options
                // do not have one shared grammar: fail closed rather than assuming
                // the outer command's approval covers its delegated program.
                if [
                    "eval", "source", ".", "bash", "sh", "dash", "zsh", "ksh", "env", "sudo", "su",
                    "command", "exec", "xargs", "find", "fd", "trap", "alias", "unalias", "unset",
                    "set", "export", "python", "python3", "node", "ruby", "perl", "time", "nohup",
                    "timeout", "nice", "parallel", "doas", "setsid", "stdbuf", "watch", "flock",
                    "builtin", "coproc", "fc", "busybox",
                ]
                .contains(&name)
                    || name
                        .chars()
                        .any(|c| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-'))
                {
                    uncertain = true;
                }
                let file_operands = [
                    "cat", "head", "tail", "wc", "ls", "stat", "readlink", "file", "rm", "touch",
                    "mkdir", "rmdir", "unlink", "cp", "mv", "install", "tee", "chmod", "chown",
                    "chgrp", "ln", "truncate",
                ]
                .contains(&name);
                let mut cursor = node.walk();
                let mut options_ended = false;
                for argument in node.children_by_field_name("argument", &mut cursor) {
                    let value = argument
                        .utf8_text(command.as_bytes())
                        .unwrap_or("")
                        .trim_matches(['\'', '"']);
                    if dynamic_path(value) {
                        uncertain = true;
                        continue;
                    }
                    if value == "--" && !options_ended {
                        options_ended = true;
                        continue;
                    }
                    let value = if file_operands && !options_ended && value.starts_with('-') {
                        value
                            .split_once('=')
                            .map(|(_, value)| value)
                            .unwrap_or(value)
                    } else {
                        value
                    };
                    if !value.is_empty()
                        && (options_ended || !value.starts_with('-'))
                        && (file_operands
                            || value.contains('/')
                            || value.starts_with('.')
                            || resolve(value, cwd, home).exists())
                    {
                        checks.extend(path_checks(policy, value, cwd, home, None)?);
                    }
                }
                if name == "cd" {
                    uncertain = true;
                }
            }
            "file_redirect" => {
                let mut cursor = node.walk();
                // A descriptor can precede the operator (e.g. '3<file').
                // Use the operator token, not the beginning of the source text.
                let operator = node
                    .children(&mut cursor)
                    .find(|child| !child.is_named())
                    .context("Missing redirect operator")?;
                if let Some(destination) = node.child_by_field_name("destination") {
                    let path = destination
                        .utf8_text(command.as_bytes())
                        .unwrap_or("")
                        .trim_matches(['\'', '"']);
                    if dynamic_path(path) {
                        uncertain = true;
                    } else {
                        checks.extend(path_checks(
                            policy,
                            path,
                            cwd,
                            home,
                            if operator.kind().starts_with('<') {
                                Some("read")
                            } else {
                                Some("write")
                            },
                        )?);
                    }
                }
            }
            "command_substitution"
            | "process_substitution"
            | "function_definition"
            | "variable_assignment"
            | "expansion"
            | "simple_expansion"
            | "subshell"
            | "brace_expression"
            | "arithmetic_expansion" => uncertain = true,
            _ => {}
        }
        let mut cursor = node.walk();
        nodes.extend(node.named_children(&mut cursor));
    }
    if !has_command {
        checks.push(whole);
    }
    if uncertain {
        // Fail closed when we cannot prove that configured denials are respected.
        let has_deny = policy.to_string().contains("\"deny\"");
        checks.push(Check {
            action: if has_deny { "deny" } else { "ask" }.into(),
            rule: "bash: indirect or dynamic command".into(),
            surface: "bash".into(),
            command: Some(command.into()),
            request_only: true,
            reason: Some("Cannot safely analyze this shell command".into()),
        });
    }
    Ok(checks)
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn last_rule_wins_and_stars_cross_directories() {
        let home = Path::new("/home/test");
        assert!(matches("*.env", "a/b/.env", home));
        assert!(matches("git diff *", "git diff", home));
        let policy = json!({"read":{"*":"allow","*.env":"deny","*.env.example":"allow"}});
        assert_eq!(
            check(&policy, "read", &["a/.env".into()], home).action,
            "deny"
        );
        assert_eq!(
            check(&policy, "read", &["a/.env.example".into()], home).action,
            "allow"
        );
    }
    #[test]
    fn nested_commands_cannot_bypass_denials() {
        let policy = json!({"*":"allow","bash":{"*":"allow","rm *":"deny"}});
        for command in [
            "echo ok; rm file",
            "eval 'rm file'",
            "bash -c 'rm file'",
            "echo $(rm file)",
        ] {
            assert!(
                bash_checks(&policy, command, Path::new("/tmp"), Path::new("/tmp"))
                    .unwrap()
                    .iter()
                    .any(|c| c.action == "deny"),
                "{command}"
            );
        }
    }
    #[test]
    fn indirect_commands_cannot_bypass_denials_or_gain_rule_scoped_approval() {
        let root = tempfile::tempdir().unwrap();
        for command in [
            "nohup touch protected",
            "nice -n 5 touch protected",
            "setsid touch protected",
            "stdbuf -oL touch protected",
            "timeout 10 touch protected",
            "flock lock touch protected",
            "dash -c 'touch protected'",
            "ksh -c 'touch protected'",
            "nohup nice touch protected",
        ] {
            let denied = bash_checks(
                &json!({"*":"allow","bash":{"touch *":"deny"}}),
                command,
                root.path(),
                root.path(),
            )
            .unwrap();
            assert!(denied.iter().any(|c| c.action == "deny"), "{command}");
            let uncertain =
                bash_checks(&json!({"*":"allow"}), command, root.path(), root.path()).unwrap();
            assert!(
                uncertain
                    .iter()
                    .any(|c| c.action == "ask" && c.request_only),
                "{command}"
            );
        }
    }
    #[test]
    fn missing_file_operands_are_checked_and_plain_arguments_are_not_paths() {
        let root = tempfile::tempdir().unwrap();
        let policy = json!({"*":"allow","path_write":{"protected":"deny"}});
        for command in [
            "touch protected",
            "mkdir protected",
            "cp source protected",
            "cp --target-directory=protected source",
            "mv source protected",
            "install source protected",
            "tee protected",
            "truncate -s 0 protected",
            "touch -- protected",
            "touch 'protected'",
        ] {
            let checks = bash_checks(&policy, command, root.path(), root.path()).unwrap();
            assert!(
                checks
                    .iter()
                    .any(|c| c.rule == "path_write: protected" && c.action == "deny"),
                "{command}"
            );
            assert!(!root.path().join("protected").exists());
        }
        let checks = bash_checks(
            &json!({"*":"allow","path_write":{"-protected":"deny"}}),
            "touch -- -protected",
            root.path(),
            root.path(),
        )
        .unwrap();
        assert!(
            checks
                .iter()
                .any(|c| c.rule == "path_write: -protected" && c.action == "deny")
        );
        let checks = bash_checks(&policy, "echo protected", root.path(), root.path()).unwrap();
        assert!(checks.iter().all(|c| c.action == "allow"));
        let checks = bash_checks(
            &json!({"*":"allow"}),
            "touch allowed",
            root.path(),
            root.path(),
        )
        .unwrap();
        assert!(checks.iter().all(|c| c.action == "allow"));
    }
    #[test]
    fn literal_redirects_check_their_read_or_write_direction() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("secret"), "private").unwrap();
        for command in ["cat < secret", "cat 0<secret", "cat 3<secret"] {
            let checks = bash_checks(
                &json!({"*":"allow","path_read":{"secret":"deny"}}),
                command,
                root.path(),
                root.path(),
            )
            .unwrap();
            assert!(
                checks
                    .iter()
                    .any(|c| c.action == "deny" && c.surface == "path_read"),
                "{command}"
            );
        }
        for command in [
            "printf x > secret",
            "printf x 1>secret",
            "printf x 2>>secret",
        ] {
            let checks = bash_checks(
                &json!({"*":"allow","path_write":{"secret":"deny"}}),
                command,
                root.path(),
                root.path(),
            )
            .unwrap();
            assert!(
                checks
                    .iter()
                    .any(|c| c.action == "deny" && c.surface == "path_write"),
                "{command}"
            );
        }
    }
    #[test]
    fn read_write_redirects_cannot_bypass_read_or_write_denials() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("secret"), "private").unwrap();
        for surface in ["path_read", "path_write"] {
            let mut policy = json!({"*":"allow"});
            policy[surface] = json!({"secret":"deny"});
            for command in ["printf overwritten 3<>secret >&3", "true <>secret"] {
                let checks = bash_checks(&policy, command, root.path(), root.path()).unwrap();
                assert!(
                    checks.iter().any(|check| check.action == "deny"),
                    "{surface}: {command}: {checks:?}"
                );
            }
        }
    }

    #[test]
    fn redirects_use_the_same_dynamic_path_checks_as_arguments() {
        let root = tempfile::tempdir().unwrap();
        for command in [
            "cat < ../secret",
            "printf x > ../secret",
            "cat < secret*",
            "cat < secret?",
            "cat < secret{1,2}",
            "cat < sec\\ret",
            "cat < $TARGET",
        ] {
            for action in ["ask", "deny"] {
                let policy = if action == "deny" {
                    json!({"*":"allow","path_read":{"secret":"deny"}})
                } else {
                    json!({"*":"allow"})
                };
                let checks = bash_checks(&policy, command, root.path(), root.path()).unwrap();
                assert!(
                    checks.iter().any(|c| c.action == action && c.request_only),
                    "{command}: {action}"
                );
            }
        }
    }
    #[cfg(unix)]
    #[test]
    fn parent_segments_follow_symlinks_before_resolving_existing_or_new_paths() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(outside.path().join("child")).unwrap();
        std::fs::write(outside.path().join("secret"), "private").unwrap();
        std::os::unix::fs::symlink(outside.path().join("child"), root.path().join("link")).unwrap();
        let policy =
            json!({"*":"allow","external_directory_read":"deny","external_directory_write":"deny"});
        for file in ["secret", "new"] {
            let input = format!("link/../{file}");
            assert_eq!(
                canonical(&resolve(&input, root.path(), root.path())).unwrap(),
                std::fs::canonicalize(outside.path()).unwrap().join(file)
            );
            for tool in ["read", "write", "edit"] {
                let checks = evaluate(
                    &policy,
                    tool,
                    &json!({"path":input}),
                    root.path(),
                    root.path(),
                )
                .unwrap();
                assert!(checks.iter().any(|c| c.action == "deny"), "{tool}: {input}");
            }
            for command in [format!("cat < {input}"), format!("printf x > {input}")] {
                let checks = bash_checks(&policy, &command, root.path(), root.path()).unwrap();
                assert!(checks.iter().any(|c| c.action == "deny"), "{command}");
            }
        }
    }
    #[cfg(unix)]
    #[test]
    fn checks_write_through_symlinked_ancestors() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("link")).unwrap();
        let checks = path_checks(
            &json!({"*":"allow","external_directory_write":"deny"}),
            "link/new",
            root.path(),
            root.path(),
            Some("write"),
        )
        .unwrap();
        assert!(checks.iter().any(|c| c.action == "deny"));
    }
}
