//! Direct argv execution using the shared sandbox/process owner, without a shell.
use super::*;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    program: String,
    #[serde(default)]
    args: Vec<String>,
    timeout: Option<f64>,
    #[serde(default)]
    reuse_validation: bool,
}
pub(super) fn declaration() -> Value {
    json!({"type":"function","function":{"name":"exec","description":"Execute one program with an argument array in the session workspace under the same write sandbox as the shell. Prefer for build/check/test: its exit code cannot be masked by a pipeline or tail. No shell interpolation. Output is bounded; cancellation owns the process group. Common heavy builds share one session-wide build slot. A nonzero exit is not permission to retry side effects.","parameters":{"type":"object","properties":{
        "program":{"type":"string","description":"Executable path or name, not a shell script."},
        "args":{"type":"array","description":"Literal argument array, without interpolation.","items":{"type":"string"},"maxItems":256},
        "reuse_validation":{"type":"boolean","default":false,"description":"Opt in to reuse successful Cargo validation for identical local inputs/compiler/environment. Only for checks independent of network, clock or external state; receipts identify actual execution."},
        "timeout":{"type":"number","exclusiveMinimum":0,"default":60,"description":"Maximum execution time in seconds, excluding build queue wait."},
        "sandbox_permissions":{"type":"string","enum":["danger-full-access"],"description":"Request user approval for this exact operation once without write confinement."},
        "justification":{"type":"string","minLength":1,"maxLength":4000,"description":"Reason for the requested one-call escalation."}
    },"required":["program"],"additionalProperties":false}}})
}
pub(super) fn validate(args: &Value) -> Result<()> {
    let args: Args = serde_json::from_value(args.clone())?;
    ensure!(
        !args.program.is_empty()
            && !args.program.starts_with('-')
            && !args.program.contains(['\0', '\r', '\n'])
            && args.args.len() <= 256
            && args.args.iter().all(|a| !a.contains('\0'))
            && args.program.len() + args.args.iter().map(String::len).sum::<usize>() <= 128 * 1024,
        "Invalid exec parameters"
    );
    ensure!(
        args.timeout
            .is_none_or(|t| t.is_finite() && t > 0.0 && t <= 86400.0 * 365.0),
        "Invalid exec timeout"
    );
    Ok(())
}
pub(super) async fn execute(
    args: Value,
    cwd: &Path,
    cancel: &CancellationToken,
) -> Result<ToolOutput> {
    validate(&args)?;
    let args: Args = serde_json::from_value(args)?;
    let processes = ChildProcesses::current();
    let scheduling_key = std::iter::once(args.program.as_str())
        .chain(args.args.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ");
    let _build_slot = processes.shell_slot(&scheduling_key, cancel).await?;
    let before = if args.reuse_validation && validation::eligible(&args.program, &args.args) {
        validation::fingerprint(&args.program, &args.args, cwd, cancel)
            .await
            .ok()
    } else {
        None
    };
    if let Some((key, _)) = &before
        && let Some(mut cached) = processes.validations.get(key)
    {
        if let Some(metadata) = &mut cached.structured {
            let source_id = metadata["validation"]["id"].clone();
            metadata["validation"]["id"] = json!(uuid::Uuid::new_v4().to_string());
            metadata["validation"]["reused_from_id"] = source_id;
            metadata["validation"]["reused"] = json!(true);
            metadata["validation"]["executed"] = json!(false);
        }
        return Ok(cached);
    }
    let mut command = Command::new(&args.program);
    command.args(&args.args);
    let mut output = run_command(
        command,
        Duration::from_secs_f64(args.timeout.unwrap_or(60.0)),
        cwd,
        cancel,
        &args.program,
    )
    .await?;
    let metadata = output
        .structured
        .get_or_insert_with(|| json!({"exitCode":0}));
    metadata["program"] = json!(args.program);
    metadata["execution"] = json!("argv");
    if let Some((key, before_tree)) = before {
        let stable = !output.is_error
            && metadata["exitCode"] == json!(0)
            && validation::fingerprint(&args.program, &args.args, cwd, cancel)
                .await
                .is_ok_and(|(after_key, after_tree)| after_key == key && after_tree == before_tree);
        metadata["validation"] = json!({
            "id": uuid::Uuid::new_v4().to_string(),
            "source_environment_sha256": key,
            "executed": true,
            "reused": false,
            "reusable": stable,
            "assumptions": "Explicitly certified as independent of clock, network and external state; build artifacts are not guaranteed by this receipt."
        });
        if stable {
            processes.validations.put(key, output.clone());
        }
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn argument_metacharacters_remain_literal_and_failure_is_not_masked() {
        let directory = tempfile::tempdir().unwrap();
        let args = if cfg!(windows) {
            json!({"program":"cmd.exe","args":["/c","exit 7"]})
        } else {
            json!({"program":"/bin/sh","args":["-c","printf '%s' \"$1\"; exit 7","sh","a'b; $(touch must-not-exist)"]})
        };
        let output = execute(args, directory.path(), &CancellationToken::new())
            .await
            .unwrap();
        assert!(output.is_error, "{}", output.text);
        assert_eq!(output.structured.as_ref().unwrap()["exitCode"], 7);
        if cfg!(unix) {
            assert!(output.text.contains("a'b; $(touch must-not-exist)"));
            assert!(!directory.path().join("must-not-exist").exists());
        }
    }

    #[tokio::test]
    async fn validation_reuse_declines_ancestor_projects_and_quoted_external_dependencies() {
        let directory = tempfile::tempdir().unwrap();
        let project = directory.path().join("project");
        let helper = directory.path().join("helper");
        for (path, name) in [(&project, "project"), (&helper, "helper")] {
            std::fs::create_dir_all(path.join("src")).unwrap();
            std::fs::write(path.join("src/lib.rs"), "pub fn value() {}\n").unwrap();
            std::fs::write(
                path.join("Cargo.toml"),
                format!("[package]\nname = {name:?}\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
            )
            .unwrap();
        }
        std::fs::create_dir(project.join("docs")).unwrap();
        let cancel = CancellationToken::new();
        let first = execute(
            json!({"program":"cargo","args":["check","--offline"]}),
            &project,
            &cancel,
        )
        .await
        .unwrap();
        assert!(!first.is_error, "{}", first.text);
        assert!(
            validation::fingerprint("cargo", &["check".into()], &project.join("docs"), &cancel)
                .await
                .is_err()
        );
        use std::io::Write;
        std::fs::OpenOptions::new()
            .append(true)
            .open(project.join("Cargo.toml"))
            .unwrap()
            .write_all(b"\n[dependencies.helper]\n\"path\" = \"../helper\"\n")
            .unwrap();
        let first = execute(
            json!({"program":"cargo","args":["check","--offline"]}),
            &project,
            &cancel,
        )
        .await
        .unwrap();
        assert!(!first.is_error, "{}", first.text);
        assert!(
            validation::fingerprint("cargo", &["check".into()], &project, &cancel)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn opt_in_cargo_validation_reuses_identical_pass_invalidates_on_edits_and_never_caches_failures()
     {
        let workspace = tempfile::tempdir().unwrap();
        let src_dir = workspace.path().join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::write(
            workspace.path().join("Cargo.toml"),
            "[package]\nname = \"tiny_val_fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(
            workspace.path().join("Cargo.lock"),
            "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n\n[[package]]\nname = \"tiny_val_fixture\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::write(
            src_dir.join("lib.rs"),
            "pub fn add(a: i32, b: i32) -> i32 { a + b }\n",
        )
        .unwrap();

        let processes = ChildProcesses::default();
        let cancel = CancellationToken::new();
        processes
            .scope(async {
                // 1. Default `reuse_validation: false` executes without validation caching.
                let default_out = execute(
                    json!({"program": "cargo", "args": ["check", "--locked", "--offline"]}),
                    workspace.path(),
                    &cancel,
                )
                .await
                .unwrap();
                assert!(!default_out.is_error, "{}", default_out.text);
                assert!(default_out.structured.as_ref().unwrap()["validation"].is_null());

                // 2. First opt-in call executes and records a reusable receipt.
                let first = execute(
                    json!({
                        "program": "cargo",
                        "args": ["check", "--locked", "--offline"],
                        "reuse_validation": true
                    }),
                    workspace.path(),
                    &cancel,
                )
                .await
                .unwrap();
                assert!(!first.is_error, "{}", first.text);
                let first_val = &first.structured.as_ref().unwrap()["validation"];
                assert_eq!(first_val["executed"], true);
                assert_eq!(first_val["reused"], false);
                assert_eq!(first_val["reusable"], true);
                let first_id = first_val["id"].as_str().unwrap().to_owned();

                // 3. Second identical opt-in call reuses the certified receipt without re-running Cargo.
                let second = execute(
                    json!({
                        "program": "cargo",
                        "args": ["check", "--locked", "--offline"],
                        "reuse_validation": true
                    }),
                    workspace.path(),
                    &cancel,
                )
                .await
                .unwrap();
                assert!(!second.is_error);
                let second_val = &second.structured.as_ref().unwrap()["validation"];
                assert_eq!(second_val["executed"], false);
                assert_eq!(second_val["reused"], true);
                assert_eq!(second_val["reused_from_id"], first_id);
                assert_ne!(second_val["id"].as_str().unwrap(), first_id);

                // 4. Editing source or adding an untracked file invalidates the cache.
                std::fs::write(workspace.path().join("untracked.txt"), "note").unwrap();
                let after_untracked = execute(
                    json!({
                        "program": "cargo",
                        "args": ["check", "--locked", "--offline"],
                        "reuse_validation": true
                    }),
                    workspace.path(),
                    &cancel,
                )
                .await
                .unwrap();
                assert!(!after_untracked.is_error);
                let untracked_val = &after_untracked.structured.as_ref().unwrap()["validation"];
                assert_eq!(untracked_val["executed"], true);
                assert_eq!(untracked_val["reused"], false);

                // 5. Failing validation is never cached.
                std::fs::write(src_dir.join("lib.rs"), "pub fn broken( -> i32 {}\n").unwrap();
                let failed1 = execute(
                    json!({
                        "program": "cargo",
                        "args": ["check", "--locked", "--offline"],
                        "reuse_validation": true
                    }),
                    workspace.path(),
                    &cancel,
                )
                .await
                .unwrap();
                assert!(failed1.is_error);
                assert_eq!(
                    failed1.structured.as_ref().unwrap()["validation"]["reusable"],
                    false
                );

                let failed2 = execute(
                    json!({
                        "program": "cargo",
                        "args": ["check", "--locked", "--offline"],
                        "reuse_validation": true
                    }),
                    workspace.path(),
                    &cancel,
                )
                .await
                .unwrap();
                assert!(failed2.is_error);
                assert_eq!(
                    failed2.structured.as_ref().unwrap()["validation"]["executed"],
                    true
                );
                assert_eq!(
                    failed2.structured.as_ref().unwrap()["validation"]["reused"],
                    false
                );
            })
            .await;
    }
}
