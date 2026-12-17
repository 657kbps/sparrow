use super::*;

#[test]
fn structured_output_limit_preserves_types_and_exact_byte_boundary() {
    let value = json!({"answer":42,"text":"中文\nquote\""});
    let bytes = value.to_string().len();
    let output = ToolOutput {
        text: "x".repeat(OUTPUT_LIMIT - bytes),
        structured: Some(value.clone()),
        ..Default::default()
    }
    .limit_structured();
    assert_eq!(output.structured, Some(value.clone()));
    assert_eq!(output.text.len() + bytes, OUTPUT_LIMIT);
    let output = ToolOutput {
        text: "x".repeat(OUTPUT_LIMIT - bytes + 1),
        structured: Some(value),
        ..Default::default()
    }
    .limit_structured();
    assert!(output.structured.is_none());
    assert!(output.text.starts_with("[Structured output omitted:"));
    assert!(output.text.len() <= OUTPUT_LIMIT + "\n[Output truncated]".len());
}

#[test]
fn oversized_structured_output_keeps_useful_text_images_and_error_status() {
    let images = vec![json!({"image_url":{"url":"data:image/png;base64,test"}})];
    let output = ToolOutput {
        text: "useful text".into(),
        structured: Some(json!({"large":"中文".repeat(OUTPUT_LIMIT)})),
        images: images.clone(),
        is_error: true,
    }
    .limit_structured();
    assert!(output.structured.is_none());
    assert!(output.text.contains("useful text"));
    assert!(output.text.contains("50 KiB"));
    assert!(output.is_error);
    assert_eq!(output.images, images);
    let bounded_text = output.text.clone();
    assert_eq!(output.limit_structured().text, bounded_text);
}

#[test]
fn tool_validation_rejects_invalid_arguments_before_execution() {
    for (name, args) in [
        (SHELL_TOOL, json!({"command":"true","timeout":"60"})),
        (SHELL_TOOL, json!({"command":"true","unexpected":true})),
        ("read", json!({"path":""})),
        ("read", json!({"path":"a.txt","offset":0})),
        ("read", json!({"path":"a.txt","limit":0})),
        ("write", json!({"path":"","content":"x"})),
        ("edit", json!({"path":"a.txt","edits":[]})),
        (
            "edit",
            json!({"path":"a.txt","edits":[{"oldText":"","newText":"b"}]}),
        ),
        ("unknown", json!({})),
    ] {
        assert!(validate(name, &args).is_err(), "{name}: {args}");
    }
}

#[tokio::test]
async fn shell_retention_uses_small_byte_and_line_budgets_and_keeps_full_logs() {
    let unicode_output = "中文🦀".repeat(TEXT_OUTPUT_LIMIT);
    let line_output: String = (0..700).map(|line| format!("line {line}\n")).collect();
    for full in [
        unicode_output.into_bytes(),
        line_output.into_bytes(),
        vec![0xff; TEXT_OUTPUT_LIMIT],
    ] {
        let mut buffer = OutputBuffer::new().unwrap();
        // Exercise incremental collection, not only a single oversized chunk.
        for chunk in full.chunks(4096) {
            buffer.append(chunk).await.unwrap();
        }
        let retained = buffer.finish().await.unwrap();
        assert!(retained.len() <= TEXT_OUTPUT_LIMIT);
        let (tail, path) = retained
            .rsplit_once("\n[Output truncated. Full output: ")
            .unwrap();
        assert!(tail.lines().count() <= TEXT_LINE_LIMIT);
        if full.starts_with(b"line 0\n") {
            assert_eq!(
                tail,
                String::from_utf8_lossy(&full)
                    .split_once("line 199\n")
                    .unwrap()
                    .1
            );
        }
        let path = path.strip_suffix(']').unwrap();
        assert_eq!(tokio::fs::read(path).await.unwrap(), full);
        tokio::fs::remove_file(path).await.unwrap();
    }
}

#[test]
fn all_builtin_tool_parameters_have_concise_generic_descriptions() {
    fn check(schema: &Value, path: &str) {
        if let Some(description) = schema.get("description").and_then(Value::as_str) {
            assert!(
                description.chars().count() <= 200,
                "Parameter description is too long: {path}"
            );
            let normalized = description.to_lowercase();
            for term in ["sparrow", "thinkinglevelmap", "linux", "windows", "bash"] {
                assert!(
                    !normalized.contains(term),
                    "Parameter description contains {term}: {path}"
                );
            }
        }
        if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
            for (name, parameter) in properties {
                let path = format!("{path}.{name}");
                assert!(
                    parameter["description"]
                        .as_str()
                        .is_some_and(|description| !description.trim().is_empty()),
                    "Missing parameter description: {path}"
                );
                check(parameter, &path);
            }
        }
        for keyword in ["items", "additionalProperties", "$defs", "definitions"] {
            if let Some(child) = schema.get(keyword) {
                if matches!(keyword, "$defs" | "definitions") {
                    if let Some(definitions) = child.as_object() {
                        for (name, definition) in definitions {
                            check(definition, &format!("{path}.{keyword}.{name}"));
                        }
                    }
                } else {
                    check(child, &format!("{path}.{keyword}"));
                }
            }
        }
        for keyword in ["oneOf", "anyOf", "allOf", "prefixItems"] {
            if let Some(branches) = schema.get(keyword).and_then(Value::as_array) {
                for (index, branch) in branches.iter().enumerate() {
                    check(branch, &format!("{path}.{keyword}[{index}]"));
                }
            }
        }
    }

    let mut declarations = definitions();
    // Web tools are conditional at runtime, but their schemas must always comply.
    declarations.extend(crate::core::web::definitions());
    for declaration in declarations {
        jsonschema::validator_for(&declaration.parameters)
            .unwrap_or_else(|error| panic!("Invalid schema for {}: {error}", declaration.name));
        check(&declaration.parameters, &declaration.name);
    }
}

#[test]
fn shell_and_mcp_usage_is_described_on_parameters() {
    let declarations = definitions();
    let parameter_description = |tool: &str, parameter: &str| {
        declarations
            .iter()
            .find(|declaration| declaration.name == tool)
            .unwrap()
            .parameters["properties"][parameter]["description"]
            .as_str()
            .unwrap()
    };
    assert!(parameter_description(SHELL_TOOL, "timeout").contains("seconds"));
    assert_eq!(
        parameter_description(SHELL_TOOL, "command"),
        "Shell command or script to execute."
    );
    assert!(parameter_description("mcp", "describe").contains("server:tool"));
    for tool in ["write", "edit", SHELL_TOOL] {
        assert!(parameter_description(tool, "sandbox_permissions").contains("write sandbox"));
        assert!(parameter_description(tool, "justification").contains("sandbox_permissions"));
    }
}

#[test]
fn shell_description_advertises_small_output_and_targeted_queries() {
    let definitions = definitions();
    let description = &definitions
        .iter()
        .find(|tool| tool.name == SHELL_TOOL)
        .unwrap()
        .description;
    assert!(description.contains("500 lines/16 KiB"));
    assert!(!description.contains("2000 lines/50 KiB"));
}

#[cfg(unix)]
#[tokio::test]
async fn bash_cancellation_works_with_open_and_closed_output_pipes() {
    for close_pipes in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let cancel = CancellationToken::new();
        let command = format!(
            "{}printf ready > ready; sleep 30 & wait",
            if close_pipes { "exec 1>&- 2>&-; " } else { "" }
        );
        let operation = bash(
            BashArgs {
                command,
                timeout: Some(30.0),
            },
            root.path(),
            &cancel,
        );
        let controller = async {
            while !root.path().join("ready").exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            cancel.cancel();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(operation, controller)
        })
        .await
        .unwrap();
        let result = result.unwrap();
        assert!(result.is_error);
        assert!(result.text.contains("Command cancelled"));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn cancellation_does_not_advertise_sandbox_escalation() {
    let root = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let operation = bash(
        BashArgs {
            command: "printf ready > ready; sleep 30 & wait".into(),
            timeout: Some(30.0),
        },
        root.path(),
        &cancel,
    );
    let controller = async {
        while !root.path().join("ready").exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        cancel.cancel();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(operation, controller)
    })
    .await
    .unwrap();
    let result = result.unwrap();
    assert_eq!(
        result.structured.unwrap()["errorCode"],
        "command_cancelled",
        "{}",
        result.text
    );
    assert!(
        !result.text.contains("sandbox: workspace-write"),
        "the user stopped the command; there is nothing to escalate: {}",
        result.text
    );
}

#[cfg(unix)]
#[tokio::test]
async fn exit_deadline_kills_bash_children_without_polling_the_tool() {
    let root = tempfile::tempdir().unwrap();
    let processes = crate::core::process::ChildProcesses::default();
    let cancel = CancellationToken::new();
    let mut operation = Box::pin(processes.clone().scope(bash(
        BashArgs {
            command: "(while [ ! -f release ]; do sleep 0.01; done; touch late) & printf ready > started; wait".into(),
            timeout: Some(60.0),
        },
        root.path(),
        &cancel,
    )));
    tokio::select! {
        result = &mut operation => panic!("Bash finished before release: {:?}", result.err()),
        ready = tokio::time::timeout(Duration::from_secs(3), async {
            while !root.path().join("started").exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }) => ready.unwrap(),
    }
    // The tool future is deliberately not polled during forced termination.
    // A cancellation branch or kill_on_drop would not be enough here.
    processes.terminate();
    std::fs::write(root.path().join("release"), "go").unwrap();
    let result = tokio::time::timeout(Duration::from_secs(2), operation)
        .await
        .unwrap()
        .unwrap();
    assert!(result.is_error);
    assert!(!root.path().join("late").exists());
}

#[cfg(target_os = "linux")]
/// A reaped PID reports ENOENT, or ESRCH when procfs revalidates a `/proc/<pid>/stat`
/// opened while the task was still alive but reads it after it exited.
fn process_is_gone(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::ENOENT | libc::ESRCH))
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn bash_cancellation_terminates_descendants_not_only_the_shell() {
    let root = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let operation = bash(
        BashArgs {
            command: "sleep 30 & printf '%s' $! > child; wait".into(),
            timeout: Some(30.0),
        },
        root.path(),
        &cancel,
    );
    let controller = async {
        let pid = loop {
            if let Ok(pid) = tokio::fs::read_to_string(root.path().join("child")).await
                && let Ok(pid) = pid.parse::<u32>()
            {
                break pid;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        cancel.cancel();
        pid
    };
    let (result, pid) = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(operation, controller)
    })
    .await
    .unwrap();
    assert!(result.unwrap().is_error);
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match tokio::fs::read_to_string(format!("/proc/{pid}/stat")).await {
                Err(error) if process_is_gone(&error) => break,
                Ok(stat)
                    if stat
                        .rsplit_once(") ")
                        .is_some_and(|(_, rest)| rest.starts_with('Z')) =>
                {
                    break;
                }
                Err(error) => panic!("{error}"),
                _ => tokio::time::sleep(Duration::from_millis(5)).await,
            }
        }
    })
    .await
    .expect("descendant survived cancellation");
}

#[cfg(unix)]
async fn pid_from_file(path: &std::path::Path) -> u32 {
    loop {
        if let Ok(text) = tokio::fs::read_to_string(path).await
            && let Ok(pid) = text.parse::<u32>()
        {
            return pid;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn completed_command_leaves_nohup_background_process_running() {
    let root = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        bash(
            BashArgs {
                command: "nohup sleep 30 </dev/null >/dev/null 2>&1 & printf '%s' $! > child"
                    .into(),
                timeout: Some(30.0),
            },
            root.path(),
            &cancel,
        ),
    )
    .await
    .expect("completed command waited for its background process")
    .unwrap();
    assert!(!result.is_error, "{}", result.text);
    let pid = pid_from_file(&root.path().join("child")).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        unsafe { libc::kill(pid as i32, 0) },
        0,
        "background process was killed after command completion"
    );
    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
}

#[cfg(unix)]
#[tokio::test]
async fn background_process_holding_pipes_does_not_block_after_shell_exit() {
    let root = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        bash(
            BashArgs {
                command: "sleep 30 & printf '%s' $! > child".into(),
                timeout: Some(30.0),
            },
            root.path(),
            &cancel,
        ),
    )
    .await
    .expect("inherited pipes kept the tool waiting after the shell exited")
    .unwrap();
    assert!(!result.is_error, "{}", result.text);
    let pid = pid_from_file(&root.path().join("child")).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        unsafe { libc::kill(pid as i32, 0) },
        0,
        "background process holding pipes was killed"
    );
    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
}

#[cfg(unix)]
#[tokio::test]
async fn noisy_background_process_does_not_block_until_timeout_and_survives() {
    let root = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        bash(
            BashArgs {
                command:
                    "sh -c 'while true; do echo tick; sleep 0.02; done' & printf '%s' $! > child"
                        .into(),
                // Longer than EXIT_STDIO_MAX (500ms); without the bound this hits timeout and kills the child.
                timeout: Some(2.0),
            },
            root.path(),
            &cancel,
        ),
    )
    .await
    .expect("noisy background process blocked past test deadline")
    .unwrap();
    assert!(!result.is_error, "{}", result.text);
    let pid = pid_from_file(&root.path().join("child")).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        unsafe { libc::kill(pid as i32, 0) },
        0,
        "noisy background process was killed"
    );
    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
}

#[cfg(unix)]
#[tokio::test]
async fn quiet_background_process_survives_subsequent_writes_on_inherited_pipes() {
    let root = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        bash(
            BashArgs {
                command:
                    "sh -c 'sleep 0.25 && printf after && touch wrote' & printf '%s' $! > child"
                        .into(),
                timeout: Some(30.0),
            },
            root.path(),
            &cancel,
        ),
    )
    .await
    .expect("quiet background process blocked after shell exit")
    .unwrap();
    assert!(!result.is_error, "{}", result.text);
    let pid = pid_from_file(&root.path().join("child")).await;
    tokio::time::timeout(Duration::from_secs(2), async {
        while !root.path().join("wrote").exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("background process died from SIGPIPE on its subsequent write");
    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
}
