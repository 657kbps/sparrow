use super::*;
use crate::protocol::FilePreview;

async fn run(name: &str, args: Value, root: &Path) -> ToolOutput {
    execute(name, args, root, root, &CancellationToken::new(), false)
        .await
        .unwrap()
}

#[tokio::test]
async fn write_preview_retains_full_content_without_expanding_model_result() {
    let root = tempfile::tempdir().unwrap();
    let content = format!("\n{}\n", "  written content  \n".repeat(5000));
    let output = run(
        "write",
        json!({"path":"file","content":content}),
        root.path(),
    )
    .await;
    assert_eq!(
        std::fs::read_to_string(root.path().join("file")).unwrap(),
        content
    );
    assert_eq!(
        output.text,
        format!("Wrote {} bytes to file", content.len())
    );
    assert_eq!(
        output.file_preview,
        Some(FilePreview::Content {
            text: content,
            start_line: 1
        })
    );
}

#[tokio::test]
async fn read_preview_uses_actual_offset_and_excludes_the_pagination_notice() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("file"), "head\n\n  indented  \ntail\n").unwrap();
    let output = run(
        "read",
        json!({"path":"file","offset":2,"limit":2}),
        root.path(),
    )
    .await;
    assert_eq!(
        output.file_preview,
        Some(FilePreview::Content {
            text: "\n  indented  \n".into(),
            start_line: 2
        })
    );
    assert_eq!(output.line_ranges, [(2, 3)]);
    assert!(
        output
            .text
            .ends_with("[Output truncated. Continue with offset=4.]")
    );
    let output = run("read", json!({"path":"file","offset":99}), root.path()).await;
    assert!(output.file_preview.is_none());
}

#[tokio::test]
async fn edit_preview_diffs_actual_full_lines_for_partial_and_multiple_replacements() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("file"),
        "head\r\nlet old = 1;\r\nkeep\r\ntail",
    )
    .unwrap();
    let output = run(
        "edit",
        json!({"path":"file","edits":[
            {"oldText":"old", "newText":"new"},
            {"oldText":"tail", "newText":"end\nextra"}
        ]}),
        root.path(),
    )
    .await;
    assert_eq!(output.text, "Successfully replaced 2 block(s) in file");
    let Some(FilePreview::Diff { text }) = output.file_preview else {
        panic!("missing diff")
    };
    assert!(
        text.starts_with("--- a/file\n+++ b/file\n@@ -1,4 +1,5 @@\n"),
        "{text}"
    );
    assert!(
        text.contains("-let old = 1;\r\n+let new = 1;\r\n"),
        "{text}"
    );
    assert!(text.contains(" keep\r\n"), "{text}");
    assert!(
        text.contains("-tail\n\\ No newline at end of file"),
        "{text}"
    );
    assert!(
        text.contains("+end\r\n+extra\n\\ No newline at end of file"),
        "{text}"
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("file")).unwrap(),
        "head\r\nlet new = 1;\r\nkeep\r\nend\r\nextra"
    );
}

#[tokio::test]
async fn no_op_edits_have_an_empty_diff_and_failed_edits_do_not_mutate_files() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("file"), "same\n").unwrap();
    let output = run(
        "edit",
        json!({"path":"file","edits":[{"oldText":"same","newText":"same"}]}),
        root.path(),
    )
    .await;
    assert_eq!(
        output.file_preview,
        Some(FilePreview::Diff {
            text: String::new()
        })
    );
    assert!(
        execute(
            "edit",
            json!({"path":"file","edits":[{"oldText":"missing","newText":"new"}]}),
            root.path(),
            root.path(),
            &CancellationToken::new(),
            false
        )
        .await
        .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("file")).unwrap(),
        "same\n"
    );
}
