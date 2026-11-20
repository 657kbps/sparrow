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
        line_ranges: vec![],
        text: "useful text".into(),
        file_preview: None,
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
        ("read", json!({"path":"file","offset":0})),
        ("read", json!({"path":"file","limit":0})),
        ("read", json!({"path":"file","offset":-1})),
        ("read", json!({"path":"file","limit":1.5})),
        ("write", json!({"path":"file"})),
        ("write", json!({"path":"","content":"data"})),
        ("edit", json!({"path":"file","edits":[]})),
        (
            "edit",
            json!({"path":"file","edits":[{"oldText":"","newText":"data"}]}),
        ),
        (SHELL_TOOL, json!({"command":"true","timeout":"60"})),
        (SHELL_TOOL, json!({"command":"true","unexpected":true})),
        ("unknown", json!({})),
    ] {
        assert!(validate(name, &args).is_err(), "{name}: {args}");
    }
}

#[tokio::test]
async fn read_paginates_unicode_and_skips_long_lines_without_splitting_them() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("file");
    tokio::fs::write(
        &path,
        format!("{}\n中文🦀\nlast\n", "x".repeat(OUTPUT_LIMIT * 3)),
    )
    .await
    .unwrap();
    let cancel = CancellationToken::new();
    let result = execute(
        "read",
        json!({"path":"file","offset":2,"limit":1}),
        root.path(),
        root.path(),
        &cancel,
        false,
    )
    .await
    .unwrap();
    assert_eq!(result.text, "中文🦀\n");
    let result = execute(
        "read",
        json!({"path":"file","offset":3}),
        root.path(),
        root.path(),
        &cancel,
        false,
    )
    .await
    .unwrap();
    assert_eq!(result.text, "last\n");
    let result = execute(
        "read",
        json!({"path":"file","offset":4}),
        root.path(),
        root.path(),
        &cancel,
        false,
    )
    .await
    .unwrap();
    assert!(result.text.contains("offset beyond end"));
    tokio::fs::write(&path, b"text\0binary").await.unwrap();
    assert!(
        execute(
            "read",
            json!({"path":"file"}),
            root.path(),
            root.path(),
            &cancel,
            false
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn read_completed_explicit_pages_do_not_report_truncation() {
    let root = tempfile::tempdir().unwrap();
    let content: String = (1..=502).map(|line| format!("line {line}\n")).collect();
    tokio::fs::write(root.path().join("file"), &content)
        .await
        .unwrap();
    let cancel = CancellationToken::new();
    for (offset, limit, returned) in [(1, 1, 1), (2, 10, 10), (1, 500, 500), (501, 10, 2)] {
        let result = execute(
            "read",
            json!({"path":"file","offset":offset,"limit":limit}),
            root.path(),
            root.path(),
            &cancel,
            false,
        )
        .await
        .unwrap();
        let expected: String = (offset..offset + returned)
            .map(|line| format!("line {line}\n"))
            .collect();
        assert_eq!(result.text, expected, "offset={offset}, limit={limit}");
        assert_eq!(result.line_ranges, vec![(offset, offset + returned - 1)]);
    }
}

#[tokio::test]
async fn read_safety_limits_at_eof_do_not_report_truncation() {
    let root = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    for content in [
        "line\n".repeat(TEXT_LINE_LIMIT),
        format!("{}last", "line\n".repeat(TEXT_LINE_LIMIT - 1)),
        "x".repeat(TEXT_OUTPUT_LIMIT),
    ] {
        tokio::fs::write(root.path().join("file"), &content)
            .await
            .unwrap();
        for limit in [None, Some(TEXT_LINE_LIMIT), Some(usize::MAX)] {
            let result = execute(
                "read",
                json!({"path":"file","limit":limit}),
                root.path(),
                root.path(),
                &cancel,
                false,
            )
            .await
            .unwrap();
            assert_eq!(result.text, content);
        }
    }
}

#[tokio::test]
async fn read_does_not_validate_binary_data_after_the_returned_line_range() {
    let root = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    for (count, limit) in [(1, Some(1)), (TEXT_LINE_LIMIT, None)] {
        let page = "safe text\n".repeat(count);
        tokio::fs::write(root.path().join("file"), format!("{page}\0binary"))
            .await
            .unwrap();
        let result = execute(
            "read",
            json!({"path":"file","limit":limit}),
            root.path(),
            root.path(),
            &cancel,
            false,
        )
        .await
        .unwrap();
        if limit.is_some() {
            assert_eq!(result.text, page);
        } else {
            assert_eq!(
                result.text,
                format!(
                    "{page}\n[Output truncated. Reached the 500-line safety limit. Continue with offset=501.]"
                )
            );
        }
        assert_eq!(result.line_ranges, vec![(1, count)]);
    }
}

#[tokio::test]
async fn read_defaults_and_explicit_large_limits_preserve_line_pagination() {
    assert_eq!(TEXT_LINE_LIMIT, 500);
    let root = tempfile::tempdir().unwrap();
    let first_page = "line\n".repeat(TEXT_LINE_LIMIT);
    tokio::fs::write(root.path().join("file"), format!("{first_page}last\n"))
        .await
        .unwrap();
    let cancel = CancellationToken::new();
    for limit in [None, Some(usize::MAX)] {
        let result = execute(
            "read",
            json!({"path":"file","limit":limit}),
            root.path(),
            root.path(),
            &cancel,
            false,
        )
        .await
        .unwrap();
        assert_eq!(result.line_ranges, vec![(1, 500)]);
        assert_eq!(
            result.text,
            format!(
                "{first_page}\n[Output truncated. Reached the 500-line safety limit. Continue with offset=501.]"
            )
        );
        assert_eq!(truncate(result.text.clone()), result.text);
    }
    let next = execute(
        "read",
        json!({"path":"file","offset":501}),
        root.path(),
        root.path(),
        &cancel,
        false,
    )
    .await
    .unwrap();
    assert_eq!(next.text, "last\n");
    assert_eq!(next.line_ranges, vec![(501, 501)]);
}

#[tokio::test]
async fn read_small_byte_budget_preserves_unicode_and_the_exact_next_offset() {
    assert_eq!(TEXT_OUTPUT_LIMIT, 16 * 1024);
    let root = tempfile::tempdir().unwrap();
    let first_line = format!("{}\n", "中".repeat((TEXT_OUTPUT_LIMIT - 1) / 3));
    assert_eq!(first_line.len(), TEXT_OUTPUT_LIMIT);
    tokio::fs::write(root.path().join("file"), format!("{first_line}🦀\nlast\n"))
        .await
        .unwrap();
    let cancel = CancellationToken::new();
    for limit in [None, Some(2)] {
        let result = execute(
            "read",
            json!({"path":"file","limit":limit}),
            root.path(),
            root.path(),
            &cancel,
            false,
        )
        .await
        .unwrap();
        assert_eq!(result.line_ranges, vec![(1, 1)]);
        assert_eq!(
            result.text,
            format!(
                "{first_line}\n[Output truncated. Reached the 16 KiB byte limit. Continue with offset=2.]"
            )
        );
        assert_eq!(
            result.file_preview,
            Some(crate::protocol::FilePreview::Content {
                text: first_line.clone(),
                start_line: 1,
            })
        );
        assert_eq!(truncate(result.text.clone()), result.text);
    }
    let next = execute(
        "read",
        json!({"path":"file","offset":2}),
        root.path(),
        root.path(),
        &cancel,
        false,
    )
    .await
    .unwrap();
    assert_eq!(next.text, "🦀\nlast\n");
    assert_eq!(next.line_ranges, vec![(2, 3)]);
}

#[tokio::test]
async fn read_bounds_lossy_utf8_after_decoding_without_losing_the_next_line() {
    let root = tempfile::tempdir().unwrap();
    let mut line = vec![0xff; 3000];
    line.push(b'\n');
    tokio::fs::write(root.path().join("file"), line.repeat(2))
        .await
        .unwrap();
    let cancel = CancellationToken::new();
    let first = execute(
        "read",
        json!({"path":"file"}),
        root.path(),
        root.path(),
        &cancel,
        false,
    )
    .await
    .unwrap();
    assert!(first.text.len() < TEXT_OUTPUT_LIMIT);
    assert_eq!(first.line_ranges, vec![(1, 1)]);
    assert!(
        first.text.ends_with(
            "[Output truncated. Reached the 16 KiB byte limit. Continue with offset=2.]"
        )
    );
    let next = execute(
        "read",
        json!({"path":"file","offset":2}),
        root.path(),
        root.path(),
        &cancel,
        false,
    )
    .await
    .unwrap();
    assert_eq!(next.text, String::from_utf8_lossy(&line));
    assert_eq!(next.line_ranges, vec![(2, 2)]);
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
            for term in [
                "sparrow",
                "thinkinglevelmap",
                "linux",
                "windows",
                "powershell",
                "pwsh",
                "bash",
            ] {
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
fn file_shell_and_mcp_usage_is_described_on_parameters() {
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
    assert!(parameter_description("read", "offset").contains("1-based"));
    assert!(parameter_description("edit", "edits").contains("Non-overlapping"));
    assert!(parameter_description(SHELL_TOOL, "timeout").contains("seconds"));
    assert_eq!(
        parameter_description(SHELL_TOOL, "command"),
        "Shell command or script to execute."
    );
    assert!(parameter_description(SHELL_TOOL, "background").contains("immediately"));
    assert!(parameter_description("mcp", "describe").contains("server:tool"));
}

#[test]
fn read_and_shell_descriptions_advertise_small_output_and_targeted_queries() {
    let definitions = definitions();
    for name in ["read", SHELL_TOOL] {
        let description = &definitions
            .iter()
            .find(|tool| tool.name == name)
            .unwrap()
            .description;
        assert!(description.contains("500 lines/16 KiB"));
        assert!(!description.contains("2000 lines/50 KiB"));
    }
}

#[tokio::test]
async fn edit_preserves_bom_crlf_and_rejects_ambiguous_unicode_without_mutation() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("file");
    let original = "\u{feff}中文中文\r\nlast\r\n";
    tokio::fs::write(&path, original).await.unwrap();
    let cancel = CancellationToken::new();
    let result = execute(
        "edit",
        json!({"path":"file","edits":[{"oldText":"中文","newText":"changed"}]}),
        root.path(),
        root.path(),
        &cancel,
        false,
    )
    .await;
    assert!(result.is_err());
    assert_eq!(tokio::fs::read_to_string(&path).await.unwrap(), original);
    execute(
        "edit",
        json!({"path":"file","edits":[{"oldText":"中文中文\nlast","newText":"🦀\nnew"}]}),
        root.path(),
        root.path(),
        &cancel,
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        tokio::fs::read_to_string(&path).await.unwrap(),
        "\u{feff}🦀\r\nnew\r\n"
    );
}

#[tokio::test]
async fn read_images_respects_model_capabilities_and_preserves_payload() {
    use base64::Engine;
    let root = tempfile::tempdir().unwrap();
    // A one-pixel PNG; detection must use content, not the misleading suffix.
    let encoded = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aX2kAAAAASUVORK5CYII=";
    tokio::fs::write(
        root.path().join("image.txt"),
        base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap(),
    )
    .await
    .unwrap();
    let cancel = CancellationToken::new();
    let args = json!({"path":"image.txt"});
    let error = execute(
        "read",
        args.clone(),
        root.path(),
        root.path(),
        &cancel,
        false,
    )
    .await
    .err()
    .unwrap();
    assert!(error.to_string().contains("does not support images"));
    let result = execute("read", args, root.path(), root.path(), &cancel, true)
        .await
        .unwrap();
    assert_eq!(result.images.len(), 1);
    assert_eq!(
        result.images[0]["image_url"]["url"],
        format!("data:image/png;base64,{encoded}")
    );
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
                background: false,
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
            background: false,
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
            background: false,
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
            background: false,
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
