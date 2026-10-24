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
    assert_eq!(
        result.text,
        "中文🦀\n\n[Output truncated. Continue with offset=3.]"
    );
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
