//! Literal directory rules cover the directory and its immediate files only.
use super::{Policy, Rule, State};
use serde_json::json;
use std::path::Path;

#[test]
fn exact_session_file_approval_does_not_turn_into_directory_discovery() {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("target");
    std::fs::write(&target, "file").unwrap();
    let file_grant = Rule::session_path("read", target.to_string_lossy());
    let policy = Policy::new(&json!({"*":"ask"}), root.path(), root.path(), vec![])
        .unwrap()
        .with_session(vec![file_grant]);
    assert_state(&policy, "read", &target, State::Allow);
    std::fs::remove_file(&target).unwrap();
    std::fs::create_dir(&target).unwrap();
    assert_state(&policy, "read", &target, State::Ask);
    let directory_grant = Rule::session_path("read", target.to_string_lossy());
    let policy = Policy::new(&json!({"*":"ask"}), root.path(), root.path(), vec![])
        .unwrap()
        .with_session(vec![directory_grant]);
    assert_state(&policy, "read", &target, State::Allow);
    std::fs::write(target.join("child"), "private").unwrap();
    assert_state(&policy, "read", &target.join("child"), State::Ask);
}

#[test]
fn real_session_approval_entry_binds_exact_file_and_directory_types() {
    for permission in [
        json!({"*":"ask"}),
        json!({"*":"allow","read":{"target":"ask"}}),
    ] {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("target");
        std::fs::write(&target, "file").unwrap();
        let policy = Policy::new(&permission, root.path(), root.path(), vec![]).unwrap();
        let check = policy
            .gates("read", &json!({"path":"target"}))
            .unwrap()
            .into_iter()
            .find(|check| check.state == State::Ask)
            .unwrap();
        let grant = policy.session_rule(&check);
        assert!(grant.literal_path);
        let policy = policy.with_session(vec![grant]);
        assert_state(&policy, "read", &target, State::Allow);
        std::fs::remove_file(&target).unwrap();
        std::fs::create_dir(&target).unwrap();
        assert_state(&policy, "read", &target, State::Ask);
        let check = policy
            .gates("read", &json!({"path":"target"}))
            .unwrap()
            .into_iter()
            .find(|check| check.state == State::Ask)
            .unwrap();
        let grant = policy.session_rule(&check);
        assert!(grant.directory_path);
        let policy = policy.with_session(vec![grant]);
        assert_state(&policy, "read", &target, State::Allow);
        std::fs::write(target.join("child"), "private").unwrap();
        // A literal ask keeps its existing deny/ask fallback semantics for
        // unrelated children. A default ask must never approve child contents.
        if permission["*"] == "ask" {
            assert_state(&policy, "read", &target.join("child"), State::Ask);
        }
    }
}

#[test]
fn intentional_wildcard_session_rule_approvals_keep_their_scope() {
    let root = tempfile::tempdir().unwrap();
    let policy = Policy::new(
        &json!({"*":"allow","read":{"*":"ask"}}),
        root.path(),
        root.path(),
        vec![],
    )
    .unwrap();
    let check = policy
        .gates("read", &json!({"path":"a"}))
        .unwrap()
        .into_iter()
        .find(|check| check.state == State::Ask)
        .unwrap();
    let grant = policy.session_rule(&check);
    assert!(!grant.literal_path);
    assert_state(
        &policy.with_session(vec![grant]),
        "read",
        &root.path().join("b"),
        State::Allow,
    );
}

fn assert_state(policy: &Policy, tool: &str, path: &Path, state: State) {
    let gates = policy.gates(tool, &json!({"path": path})).unwrap();
    assert!(
        gates.iter().any(|gate| gate.state == state)
            && gates.iter().all(|gate| gate.state <= state),
        "{tool} {path:?}: expected {state:?}, got {gates:?}"
    );
}

#[test]
fn literal_directory_rules_cover_only_immediate_files_across_file_and_shell_gates() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("workspace");
    let home = root.path().join("home");
    let directory = home.join("example");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(directory.join("c")).unwrap();
    for file in ["a.json", "b.txt", "no-extension", "c/nested.txt"] {
        std::fs::write(directory.join(file), "content").unwrap();
    }
    for (tool, surface) in [
        ("read", "read"),
        ("write", "write"),
        ("edit", "edit"),
        ("read", "path_read"),
        ("write", "path_write"),
        ("edit", "path_write"),
        ("read", "external_read"),
        ("write", "external_write"),
        ("edit", "external_write"),
    ] {
        for pattern in [
            "~/example".to_string(),
            directory.to_string_lossy().into_owned(),
            format!("{}/", directory.display()),
            "../home/example".to_string(),
        ] {
            let policy = Policy::new(
                &json!({"*": "allow", (surface): {"*": "deny", (pattern): "allow"}}),
                &cwd,
                &home,
                vec![],
            )
            .unwrap();
            for target in [
                directory.clone(),
                directory.join("a.json"),
                directory.join("b.txt"),
                directory.join("no-extension"),
                directory.join("new.txt"),
            ] {
                assert_state(&policy, tool, &target, State::Allow);
                if surface.starts_with("path_") || surface.starts_with("external_") {
                    let command = if tool == "read" {
                        format!("cat '{}'", target.display())
                    } else {
                        format!("printf content > '{}'", target.display())
                    };
                    let gates = policy.gates("bash", &json!({"command": command})).unwrap();
                    // Missing read inputs are not known to be files; shell writes
                    // prove file creation through the redirection operator.
                    if tool != "read" || target.exists() {
                        assert!(
                            gates.iter().all(|gate| gate.state == State::Allow),
                            "{surface} {target:?}: {gates:?}"
                        );
                    }
                }
            }
            for target in [
                directory.join("c"),
                directory.join("c/nested.txt"),
                directory.join("c/new.txt"),
                directory.join("missing/new.txt"),
                home.join("example-other/a.json"),
                directory.join("../secret.txt"),
            ] {
                assert_state(&policy, tool, &target, State::Deny);
                if surface.starts_with("path_") || surface.starts_with("external_") {
                    let command = if tool == "read" {
                        format!("cat '{}'", target.display())
                    } else {
                        format!("printf content > '{}'", target.display())
                    };
                    let gates = policy.gates("bash", &json!({"command": command})).unwrap();
                    assert!(
                        gates.iter().any(|gate| gate.state == State::Deny),
                        "{surface} must not grant {target:?}: {gates:?}"
                    );
                }
            }
            if surface.starts_with("path_") || surface.starts_with("external_") {
                for target in [directory.join("c"), directory.join("new-directory")] {
                    let gates = policy
                        .gates(
                            "bash",
                            &json!({"command": format!("mkdir -p '{}'", target.display())}),
                        )
                        .unwrap();
                    assert!(
                        gates.iter().any(|gate| gate.state == State::Deny),
                        "{surface} must not grant a subdirectory: {gates:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn directory_rules_preserve_order_and_restrict_only_immediate_files() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("agents");
    std::fs::create_dir_all(directory.join("nested")).unwrap();
    for action in ["deny", "ask"] {
        let policy = Policy::new(
            &json!({"*": "allow", "write": {"*": "allow", "agents": action}}),
            root.path(),
            root.path(),
            vec![],
        )
        .unwrap();
        let state = if action == "deny" {
            State::Deny
        } else {
            State::Ask
        };
        assert_state(&policy, "write", &directory, state);
        assert_state(&policy, "write", &directory.join("new.md"), state);
        for path in [directory.join("nested"), directory.join("nested/new.md")] {
            assert_state(&policy, "write", &path, State::Allow);
        }
    }
    let policy = Policy::new(
        &json!({"*": "allow", "write": {"*": "deny", "agents": "allow", "agents/private.md": "deny"}}),
        root.path(),
        root.path(),
        vec![],
    )
    .unwrap();
    assert_state(&policy, "write", &directory.join("new.md"), State::Allow);
    assert_state(&policy, "write", &directory.join("private.md"), State::Deny);
    let policy = policy.with_session(vec![Rule::session("write", "agents/private.md")]);
    assert_state(
        &policy,
        "write",
        &directory.join("private.md"),
        State::Allow,
    );
}

#[test]
fn directory_rules_recheck_type_and_do_not_expand_exact_session_approvals() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("agents");
    let policy = Policy::new(
        &json!({"*": "allow", "write": {"*": "deny", "agents": "allow"}}),
        root.path(),
        root.path(),
        vec![],
    )
    .unwrap();
    let child = directory.join("new.md");
    assert_state(&policy, "write", &child, State::Deny);
    std::fs::write(&directory, "a regular file").unwrap();
    assert_state(&policy, "write", &directory, State::Allow);
    assert_state(&policy, "write", &child, State::Deny);
    std::fs::remove_file(&directory).unwrap();
    std::fs::create_dir(&directory).unwrap();
    assert_state(&policy, "write", &child, State::Allow);
    std::fs::remove_dir(&directory).unwrap();
    assert_state(&policy, "write", &child, State::Deny);
    std::fs::create_dir(&directory).unwrap();
    let session = Policy::new(
        &json!({"*": "allow", "write": "deny"}),
        root.path(),
        root.path(),
        vec![],
    )
    .unwrap()
    .with_session(vec![Rule::session("write", "agents")]);
    assert_state(&session, "write", &directory, State::Allow);
    assert_state(&session, "write", &child, State::Deny);
}

#[test]
fn directory_questions_record_session_approvals_for_the_requested_file() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("workspace");
    std::fs::create_dir(&cwd).unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    for surface in ["write", "path_write", "external_write"] {
        let policy = Policy::new(
            &json!({"*": "allow", (surface): {"~/agents": "ask"}}),
            &cwd,
            root.path(),
            vec![],
        )
        .unwrap();
        for (tool, args) in [
            ("write", json!({"path": root.path().join("agents/new.md")})),
            (
                "bash",
                json!({"command": format!("printf content > '{}'", root.path().join("agents/new.md").display())}),
            ),
        ] {
            if surface == "write" && tool == "bash" {
                continue;
            }
            let gates = policy.gates(tool, &args).unwrap();
            let question = gates.iter().find(|gate| gate.state == State::Ask).unwrap();
            let approved = policy
                .clone()
                .with_session(vec![policy.session_rule(question)]);
            assert!(
                approved
                    .gates(tool, &args)
                    .unwrap()
                    .iter()
                    .all(|gate| gate.state == State::Allow)
            );
            assert_state(
                &approved,
                "write",
                &root.path().join("agents/other.md"),
                State::Ask,
            );
        }
    }
}

#[test]
fn directory_file_session_approvals_do_not_follow_relative_tokens_across_cd() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("src")).unwrap();
    std::fs::create_dir(root.path().join("tests")).unwrap();
    let policy = Policy::new(
        &json!({"*": "allow", "path_write": {"*": "deny", "src": "ask"}}),
        root.path(),
        root.path(),
        vec![],
    )
    .unwrap();
    let args = json!({"command": "cd src && printf x > ./.review-file"});
    let gates = policy.gates("bash", &args).unwrap();
    let question = gates.iter().find(|gate| gate.state == State::Ask).unwrap();
    let approved = policy
        .clone()
        .with_session(vec![policy.session_rule(question)]);
    assert!(
        approved
            .gates("bash", &args)
            .unwrap()
            .iter()
            .all(|gate| gate.state == State::Allow)
    );
    assert_state(
        &approved,
        "write",
        &root.path().join("src/.review-file"),
        State::Allow,
    );
    assert_state(
        &approved,
        "write",
        &root.path().join("tests/.review-file"),
        State::Deny,
    );
    assert_state(
        &approved,
        "write",
        &root.path().join("src/other.txt"),
        State::Ask,
    );
    let gates = approved
        .gates(
            "bash",
            &json!({"command": "cd tests && printf x > ./.review-file"}),
        )
        .unwrap();
    assert!(
        gates.iter().any(|gate| gate.state == State::Deny),
        "{gates:?}"
    );
}

#[test]
fn unresolved_direct_paths_do_not_discard_directory_restrictions_or_gain_grants() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("protected");
    std::fs::create_dir(&directory).unwrap();
    for action in ["deny", "ask", "allow"] {
        let fallback = if action == "allow" { "deny" } else { "allow" };
        let policy = Policy::new(
            &json!({"*": "allow", "path_write": {"*": fallback, "protected": action}}),
            root.path(),
            root.path(),
            vec![],
        )
        .unwrap();
        for command in [
            "mkdir -p protected/missing/..",
            "mkdir -p protected/missing/../created",
            "printf content > protected/missing/../created.txt",
        ] {
            let gates = policy.gates("bash", &json!({"command": command})).unwrap();
            let expected = if action == "ask" {
                State::Ask
            } else {
                State::Deny
            };
            assert!(
                gates.iter().any(|gate| gate.state == expected),
                "{action}: {gates:?}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn directory_rules_use_canonical_file_location_and_recheck_symlink_targets() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("agents");
    let outside = root.path().join("outside");
    std::fs::create_dir_all(directory.join("nested")).unwrap();
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(directory.join("existing.md"), "content").unwrap();
    std::fs::write(outside.join("secret.md"), "secret").unwrap();
    symlink(&outside, directory.join("escape")).unwrap();
    symlink(outside.join("not-created"), directory.join("dangling")).unwrap();
    symlink(outside.join("secret.md"), directory.join("file-escape")).unwrap();
    symlink(directory.join("existing.md"), directory.join("file-alias")).unwrap();
    symlink(&directory, root.path().join("alias")).unwrap();
    symlink(&directory, directory.join("inside")).unwrap();
    let policy = Policy::new(
        &json!({"*": "allow", "write": {"*": "deny", "agents": "allow"}}),
        root.path(),
        root.path(),
        vec![],
    )
    .unwrap();
    for path in [
        "agents/escape",
        "agents/escape/new.md",
        "agents/dangling/new.md",
        "agents/file-escape",
        "agents/escape/../new.md",
        "agents/missing/../../outside/new.md",
        "agents/nested",
        "agents/nested/new.md",
    ] {
        assert_state(&policy, "write", &root.path().join(path), State::Deny);
    }
    for path in ["alias/new.md", "agents/inside/new.md", "agents/file-alias"] {
        assert_state(&policy, "write", &root.path().join(path), State::Allow);
    }
    let policy = Policy::new(
        &json!({"*": "allow", "write": {"*": "deny", "alias": "allow"}}),
        root.path(),
        root.path(),
        vec![],
    )
    .unwrap();
    assert_state(&policy, "write", &directory.join("new.md"), State::Allow);
    std::fs::remove_file(root.path().join("alias")).unwrap();
    symlink(&outside, root.path().join("alias")).unwrap();
    assert_state(&policy, "write", &directory.join("new.md"), State::Deny);
}

#[cfg(unix)]
#[test]
fn directory_questions_treat_approved_filenames_literally() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("agents");
    std::fs::create_dir(&directory).unwrap();
    let target = directory.join("file?.txt");
    std::fs::write(&target, "content").unwrap();
    let policy = Policy::new(
        &json!({"*": "allow", "write": {"*": "deny", "agents": "ask"}}),
        root.path(),
        root.path(),
        vec![],
    )
    .unwrap();
    let gates = policy.gates("write", &json!({"path": target})).unwrap();
    let question = gates.iter().find(|gate| gate.state == State::Ask).unwrap();
    let approved = policy
        .clone()
        .with_session(vec![policy.session_rule(question)]);
    assert_state(&approved, "write", &target, State::Allow);
    assert_state(&approved, "write", &directory.join("file1.txt"), State::Ask);
}

#[cfg(unix)]
#[test]
fn directory_grants_cannot_use_lexical_aliases_to_override_the_resolved_target() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("agents");
    let outside = root.path().join("outside");
    std::fs::create_dir(&directory).unwrap();
    std::fs::create_dir_all(outside.join("leaf")).unwrap();
    std::os::unix::fs::symlink(outside.join("leaf"), directory.join("escape")).unwrap();
    let policy = Policy::new(
        &json!({"*": "allow", "write": {"*": "deny", "agents": "allow"}}),
        root.path(),
        root.path(),
        vec![],
    )
    .unwrap();
    assert_state(&policy, "write", &directory.join("escape/.."), State::Deny);
    assert_state(&policy, "write", &directory, State::Allow);
}

#[test]
fn empty_patterns_do_not_implicitly_grant_the_working_directory() {
    let root = tempfile::tempdir().unwrap();
    let policy = Policy::new(
        &json!({"*": "allow", "write": {"*": "deny", "": "allow"}}),
        root.path(),
        root.path(),
        vec![],
    )
    .unwrap();
    assert_state(&policy, "write", &root.path().join("new.md"), State::Deny);
}

#[test]
fn directory_rules_do_not_expand_shell_or_mcp_patterns() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    let policy = Policy::new(
        &json!({"*": "allow", "bash": {"*": "deny", "agents": "allow"}, "mcp": {"*": "deny", "agents": "allow"}}),
        root.path(), root.path(), vec![],
    )
    .unwrap();
    for (tool, args) in [
        ("bash", json!({"command": "agents/tool"})),
        ("mcp", json!({"tool": "agents/tool"})),
    ] {
        let gates = policy.gates(tool, &args).unwrap();
        assert!(
            gates.iter().any(|gate| gate.state == State::Deny),
            "{gates:?}"
        );
    }
}
