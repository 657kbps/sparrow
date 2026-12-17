use super::{SHELL_TOOL, TEXT_LINE_LIMIT, TEXT_OUTPUT_LIMIT, ToolOutput};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::json;
use std::path::{Path, PathBuf};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio_util::sync::CancellationToken;

const MAX_READ_IMAGE_BYTES: usize = 10 * 1024 * 1024;
const MAX_EDIT_FILE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadArgs {
    pub path: String,
    pub offset: Option<usize>,
    pub limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WriteArgs {
    pub path: String,
    pub content: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EditArgs {
    pub path: String,
    pub edits: Vec<Replacement>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Replacement {
    pub old_text: String,
    pub new_text: String,
}

pub(super) async fn read(
    args: ReadArgs,
    cwd: &Path,
    home: &Path,
    accepts_images: bool,
    cancel: &CancellationToken,
) -> Result<ToolOutput> {
    let path = crate::core::paths::resolve(&args.path, cwd, home);
    let metadata = tokio::fs::metadata(&path)
        .await
        .with_context(|| format!("Cannot read {}", path.display()))?;
    if metadata.is_dir() {
        bail!(
            "{} is a directory; use {SHELL_TOOL} to list directory contents",
            args.path
        );
    }
    ensure!(metadata.is_file(), "Read only supports regular files");
    let mut file = tokio::fs::File::open(&path)
        .await
        .with_context(|| format!("Cannot read {}", path.display()))?;
    let mut header = [0; 32];
    let count = file.read(&mut header).await?;
    if let Some(kind) = infer::get(&header[..count]).filter(|kind| {
        ["image/png", "image/jpeg", "image/gif", "image/webp"].contains(&kind.mime_type())
    }) {
        ensure!(accepts_images, "The selected model does not support images");
        ensure!(
            metadata.len() <= MAX_READ_IMAGE_BYTES as u64,
            "Image exceeds 10 MiB; resize it first"
        );
        let mut bytes = header[..count].to_vec();
        file.take((MAX_READ_IMAGE_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .await?;
        ensure!(
            bytes.len() <= MAX_READ_IMAGE_BYTES,
            "Image exceeds 10 MiB; resize it first"
        );
        let data = STANDARD.encode(bytes);
        return Ok(ToolOutput {
            text: format!("Image: {}", path.display()),
            images: vec![json!({
                "type": "image_url",
                "image_url": {"url": format!("data:{};base64,{data}", kind.mime_type())}
            })],
            ..ToolOutput::default()
        });
    }
    drop(file);

    let mut reader = BufReader::new(tokio::fs::File::open(&path).await?);
    let offset = args.offset.unwrap_or(1);
    let limit = args.limit.unwrap_or(TEXT_LINE_LIMIT).min(TEXT_LINE_LIMIT);
    let mut line_number = 1;
    let mut lines = 0;
    let mut output = String::new();
    let mut buffer = Vec::with_capacity(4096);
    let mut truncation_reason = None;
    loop {
        ensure!(!cancel.is_cancelled(), "Read cancelled");
        if lines >= limit {
            if args
                .limit
                .is_none_or(|requested| requested > TEXT_LINE_LIMIT)
                && !reader.fill_buf().await?.is_empty()
            {
                truncation_reason = Some("500-line safety limit");
            }
            break;
        }
        // Bound single-line allocation so minified or binary files cannot OOM.
        buffer.clear();
        let read = (&mut reader)
            .take((TEXT_OUTPUT_LIMIT + 1) as u64)
            .read_until(b'\n', &mut buffer)
            .await?;
        if read == 0 {
            break;
        }
        ensure!(!buffer.contains(&0), "Cannot read binary file as text");
        if line_number >= offset {
            let text = String::from_utf8_lossy(&buffer);
            if text.len() > TEXT_OUTPUT_LIMIT && output.is_empty() {
                return Ok(ToolOutput::text(format!(
                    "Line {line_number} exceeds 16 KiB. Use {SHELL_TOOL} to inspect this long line in smaller chunks."
                )));
            }
            if output.len() + text.len() > TEXT_OUTPUT_LIMIT {
                truncation_reason = Some("16 KiB byte limit");
                break;
            }
            output.push_str(&text);
            lines += 1;
        } else if buffer.len() > TEXT_OUTPUT_LIMIT && !buffer.ends_with(b"\n") {
            loop {
                ensure!(!cancel.is_cancelled(), "Read cancelled");
                buffer.clear();
                if (&mut reader)
                    .take((TEXT_OUTPUT_LIMIT + 1) as u64)
                    .read_until(b'\n', &mut buffer)
                    .await?
                    == 0
                    || buffer.ends_with(b"\n")
                {
                    break;
                }
            }
        }
        line_number += 1;
    }
    if let Some(reason) = truncation_reason {
        output.push_str(&format!(
            "\n[Output truncated. Reached the {reason}. Continue with offset={}.]",
            offset + lines
        ));
    }
    if output.is_empty() {
        output = "[Empty file or offset beyond end of file]".into();
    }
    Ok(ToolOutput::text(output))
}

pub(super) async fn write_target(
    args: WriteArgs,
    target: PathBuf,
    cancel: &CancellationToken,
) -> Result<ToolOutput> {
    let bytes = args.content.len();
    replace_file(target, args.content, cancel.clone()).await?;
    Ok(ToolOutput::text(format!(
        "Wrote {bytes} bytes to {}",
        args.path
    )))
}

pub(super) async fn edit_target(
    args: EditArgs,
    target: PathBuf,
    cancel: &CancellationToken,
) -> Result<ToolOutput> {
    ensure!(!cancel.is_cancelled(), "Edit cancelled");
    let metadata = tokio::fs::metadata(&target)
        .await
        .with_context(|| format!("Cannot edit {}", target.display()))?;
    ensure!(metadata.is_file(), "Edit only supports regular files");
    ensure!(
        metadata.len() <= MAX_EDIT_FILE_BYTES,
        "File exceeds 16 MiB edit limit"
    );
    let original = tokio::fs::read_to_string(&target).await?;
    ensure!(!cancel.is_cancelled(), "Edit cancelled");
    let normalized = original.replace("\r\n", "\n");
    let mut replacements = Vec::with_capacity(args.edits.len());
    for replacement in &args.edits {
        let old = replacement.old_text.replace("\r\n", "\n");
        let start = normalized
            .find(&old)
            .context("Could not find exact oldText")?;
        let next = start + old.chars().next().context("oldText is empty")?.len_utf8();
        ensure!(
            !normalized[next..].contains(&old),
            "oldText matches more than once; provide more context"
        );
        let end = original_offset(&original, start + old.len());
        let start = original_offset(&original, start);
        let new = replacement_text(&original, start, end, &replacement.new_text);
        replacements.push((start, end, new));
    }
    replacements.sort_by_key(|(start, _, _)| *start);
    ensure!(
        replacements.windows(2).all(|pair| pair[0].1 <= pair[1].0),
        "Replacements overlap"
    );
    let ranges: Vec<(usize, usize)> = replacements
        .iter()
        .map(|(start, end, _)| {
            let first = original[..*start].bytes().filter(|b| *b == b'\n').count() + 1;
            let matched = &original[*start..*end];
            let last = first
                + matched
                    .strip_suffix('\n')
                    .unwrap_or(matched)
                    .bytes()
                    .filter(|b| *b == b'\n')
                    .count();
            (first, last)
        })
        .collect();
    let mut output = String::with_capacity(original.len());
    let mut cursor = 0;
    for (start, end, new) in &replacements {
        output.push_str(&original[cursor..*start]);
        output.push_str(new);
        cursor = *end;
    }
    output.push_str(&original[cursor..]);
    replace_file(target, output, cancel.clone()).await?;
    Ok(ToolOutput::text(format!(
        "Successfully replaced {} block(s) in {} ({})",
        replacements.len(),
        args.path,
        format_ranges(&ranges)
    )))
}

fn format_ranges(ranges: &[(usize, usize)]) -> String {
    let formatted: Vec<String> = ranges
        .iter()
        .map(|(start, end)| {
            if start == end {
                format!("line {start}")
            } else {
                format!("lines {start}-{end}")
            }
        })
        .collect();
    formatted.join(", ")
}

/// Translate an LF-normalized byte boundary back to the original text.
fn original_offset(original: &str, normalized: usize) -> usize {
    let mut offset = normalized;
    for (position, _) in original.match_indices("\r\n") {
        if position >= offset {
            break;
        }
        offset += 1;
    }
    offset
}

fn replacement_text(original: &str, start: usize, end: usize, text: &str) -> String {
    let crlf = |slice: &str| slice.find('\n').map(|at| slice[..at].ends_with('\r'));
    let use_crlf = crlf(&original[start..end])
        .or_else(|| crlf(&original[end..]))
        .or_else(|| {
            original[..start]
                .rfind('\n')
                .map(|at| original[..at].ends_with('\r'))
        })
        .unwrap_or(false);
    let text = text.replace("\r\n", "\n");
    if use_crlf {
        text.replace('\n', "\r\n")
    } else {
        text
    }
}

async fn replace_file(path: PathBuf, content: String, cancel: CancellationToken) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        use std::io::Write;
        commit_file(&path, &cancel, |file| {
            file.write_all(content.as_bytes())?;
            Ok(())
        })
    })
    .await
    .context("File writer failed")?
}

/// Stage a complete file beside its resolved target, then replace it atomically.
fn commit_file(
    path: &Path,
    cancel: &CancellationToken,
    write: impl FnOnce(&mut std::fs::File) -> Result<()>,
) -> Result<()> {
    ensure!(!cancel.is_cancelled(), "File write cancelled");
    let target = crate::core::paths::canonical(path)?;
    let parent = target.parent().context("Missing file parent")?;
    std::fs::create_dir_all(parent)?;
    let permissions = match std::fs::metadata(&target) {
        Ok(metadata) => {
            ensure!(metadata.is_file(), "Write only supports regular files");
            ensure!(!metadata.permissions().readonly(), "File is read-only");
            std::fs::OpenOptions::new().write(true).open(&target)?;
            Some(metadata.permissions())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let mut builder = tempfile::Builder::new();
    builder.prefix(".sparrow-write-");
    #[cfg(unix)]
    if permissions.is_none() {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o644));
    }
    let mut stage = builder.tempfile_in(parent)?;
    write(stage.as_file_mut())?;
    if let Some(permissions) = permissions {
        stage.as_file().set_permissions(permissions)?;
    }
    stage.as_file().sync_all()?;
    ensure!(!cancel.is_cancelled(), "File write cancelled before commit");
    stage.persist(&target).map_err(|error| error.error)?;
    #[cfg(unix)]
    std::fs::File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn read_paginates_text_and_rejects_directories_and_binary_files() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("notes.txt");
        let lines: String = (1..=600).map(|i| format!("line-{i}\n")).collect();
        tokio::fs::write(&file, &lines).await.unwrap();

        let page1 = read(
            ReadArgs {
                path: "notes.txt".into(),
                offset: None,
                limit: None,
            },
            root.path(),
            root.path(),
            false,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(page1.text.starts_with("line-1\n"));
        assert!(page1.text.contains("Continue with offset=501."));

        let page2 = read(
            ReadArgs {
                path: "notes.txt".into(),
                offset: Some(501),
                limit: Some(100),
            },
            root.path(),
            root.path(),
            false,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(page2.text.starts_with("line-501\n"));
        assert!(page2.text.ends_with("line-600\n"));
        assert!(!page2.text.contains("Output truncated"));

        let dir_err = read(
            ReadArgs {
                path: ".".into(),
                offset: None,
                limit: None,
            },
            root.path(),
            root.path(),
            false,
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(dir_err.to_string().contains("directory"));

        let binary = root.path().join("blob.bin");
        tokio::fs::write(&binary, b"abc\0def").await.unwrap();
        let bin_err = read(
            ReadArgs {
                path: "blob.bin".into(),
                offset: None,
                limit: None,
            },
            root.path(),
            root.path(),
            false,
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(bin_err.to_string().contains("binary"));
    }

    #[tokio::test]
    async fn read_returns_images_when_supported_and_rejects_when_unsupported() {
        let root = tempfile::tempdir().unwrap();
        let image_path = root.path().join("pixel.png");
        let mut bytes = Vec::new();
        image::DynamicImage::new_rgb8(2, 2)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        tokio::fs::write(&image_path, &bytes).await.unwrap();

        let err = read(
            ReadArgs {
                path: "pixel.png".into(),
                offset: None,
                limit: None,
            },
            root.path(),
            root.path(),
            false,
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("does not support images"));

        let ok = read(
            ReadArgs {
                path: "pixel.png".into(),
                offset: None,
                limit: None,
            },
            root.path(),
            root.path(),
            true,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(ok.images.len(), 1);
        assert!(
            ok.images[0]["image_url"]["url"]
                .as_str()
                .unwrap()
                .starts_with("data:image/png;base64,")
        );
    }

    #[tokio::test]
    async fn write_and_edit_commit_atomically_and_preserve_crlf() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("nested/sample.txt");
        let written = write_target(
            WriteArgs {
                path: "nested/sample.txt".into(),
                content: "one\r\ntwo\r\nthree\r\n".into(),
            },
            path.clone(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(written.text.contains("Wrote"));

        let edited = edit_target(
            EditArgs {
                path: "nested/sample.txt".into(),
                edits: vec![Replacement {
                    old_text: "two\nthree".into(),
                    new_text: "TWO\nTHREE".into(),
                }],
            },
            path.clone(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(edited.text.contains("lines 2-3"));
        assert_eq!(
            tokio::fs::read_to_string(&path).await.unwrap(),
            "one\r\nTWO\r\nTHREE\r\n"
        );

        // Ambiguous or missing matches fail without modifying the file.
        let dup_path = root.path().join("dup.txt");
        tokio::fs::write(&dup_path, "aa\naa\n").await.unwrap();
        let err = edit_target(
            EditArgs {
                path: "dup.txt".into(),
                edits: vec![Replacement {
                    old_text: "aa".into(),
                    new_text: "bb".into(),
                }],
            },
            dup_path.clone(),
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("more than once"));
        assert_eq!(
            tokio::fs::read_to_string(&dup_path).await.unwrap(),
            "aa\naa\n"
        );
    }
}
