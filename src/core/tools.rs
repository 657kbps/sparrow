use super::{
    paths::resolve,
    process::{ChildProcesses, isolate_command},
};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, LazyLock, Mutex, Weak},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
};
use tokio_util::sync::CancellationToken;

mod discovery;
mod exec;
mod feedback;
mod search;
pub(crate) mod validation;
#[cfg(windows)]
mod windows;

/// Shared safety budget for structured and explicitly paged tool results.
pub const OUTPUT_LIMIT: usize = 50 * 1024;
const LINE_LIMIT: usize = 2000;
/// File reads and shell output use a smaller budget to avoid flooding context.
pub const TEXT_OUTPUT_LIMIT: usize = 16 * 1024;
const TEXT_LINE_LIMIT: usize = 500;
/// Only the native shell is advertised and accepted on each platform.
pub const SHELL_TOOL: &str = if cfg!(windows) { "pwsh" } else { "bash" };
#[derive(Clone, Default)]
pub struct ToolOutput {
    pub structured: Option<Value>,
    /// Actual read ranges or replacement ranges in the original file (1-based).
    pub line_ranges: Vec<(usize, usize)>,
    pub text: String,
    pub images: Vec<Value>,
    pub is_error: bool,
    /// Presentation-only data; never included in model-facing tool results.
    pub file_preview: Option<crate::protocol::FilePreview>,
}
impl ToolOutput {
    /// Keep small results typed, but never persist or replay an unbounded JSON
    /// object. A fixed slice bounds serialization without allocating the whole
    /// serialized oversized result. Images retain their separate size policy.
    pub fn limit_structured(mut self) -> Self {
        if let Some(value) = &self.structured {
            let mut remaining = vec![0; OUTPUT_LIMIT.saturating_sub(self.text.len())];
            if serde_json::to_writer(std::io::Cursor::new(remaining.as_mut_slice()), value).is_err()
            {
                self.structured = None;
                self.text = truncate(format!(
                    "[Structured output omitted: exceeds the 50 KiB tool output limit]\n{}",
                    self.text
                ));
            }
        }
        self
    }

    pub fn text(text: String) -> Self {
        Self {
            text,
            ..Self::default()
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    path: String,
    offset: Option<usize>,
    limit: Option<usize>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteArgs {
    path: String,
    content: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditArgs {
    path: String,
    edits: Vec<Replacement>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Replacement {
    old_text: String,
    new_text: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BashArgs {
    command: String,
    timeout: Option<f64>,
    #[serde(default)]
    background: bool,
}
impl BashArgs {
    fn timeout_duration(&self) -> Duration {
        Duration::from_secs_f64(self.timeout.unwrap_or(60.0))
    }
}
pub fn definitions() -> Vec<super::registry::Declaration> {
    // Built-in schemas are immutable. In particular the collaboration union is
    // too large to rebuild for every projection/token estimate. Return deep
    // clones so per-session catalogs and worker filters remain isolated.
    static DEFINITIONS: std::sync::LazyLock<Vec<super::registry::Declaration>> =
        std::sync::LazyLock::new(|| {
            declarations()
                .as_array()
                .expect("Built-in tools are an array")
                .iter()
                .map(|tool| {
                    let function = &tool["function"];
                    super::registry::Declaration {
                        name: function["name"].as_str().unwrap().into(),
                        description: function["description"].as_str().unwrap().into(),
                        parameters: function["parameters"].clone(),
                        target: super::registry::Target::Builtin,
                    }
                })
                .collect()
        });
    DEFINITIONS.clone()
}
pub fn declarations() -> Value {
    let shell_description = "Run shell commands in the session workspace. By default, reads are unrestricted and writes are confined to the workspace and a private temporary directory. For necessary outside writes, request one-call escalation with sandbox_permissions and justification; never blindly replay a command after partial failure. Output retains last 500 lines/16 KiB; full truncated output saved on disk. Prefer targeted queries and bounded output. Cancellation stops the command. Use wait_background, view_background, and stop_background to manage background jobs. Background jobs survive foreground turn completion/cancellation, but not session replacement or exit.";
    let mut declarations = json!([
        {"type":"function","function":{"name":"read","description":"Read text (first 500 lines/16 KiB), an image, or a sorted, nonrecursive directory page (up to 500 entries/16 KiB; at most 10,000 entries scanned). Use directory reads to discover paths rather than guessing. Child symlinks are listed, not followed. Prefer focused ranges for large files.","parameters":{"type":"object","properties":{
            "path":{"type":"string","description":"Path of the file to read."},
            "offset":{"type":"integer","minimum":1,"description":"First text line or directory entry to read (1-based)."},
            "limit":{"type":"integer","minimum":1,"description":"Maximum number of text lines or directory entries to read (up to 500)."}
        },"required":["path"],"additionalProperties":false}}},
        {"type":"function","function":{"name":"write","description":"Create or atomically replace a UTF-8 file. Creates parent directories, follows symlinks, and preserves existing file permissions. Writes outside the session workspace and OS temp require user approval for this call.","parameters":{"type":"object","properties":{
            "path":{"type":"string","description":"Path of the file to create or replace."},
            "content":{"type":"string","description":"Complete file contents to write."}
        },"required":["path","content"],"additionalProperties":false}}},
        {"type":"function","function":{"name":"edit","description":"Apply unique, exact, non-overlapping replacements to the original file (LF/CRLF matching supported). Unmatched bytes are preserved; changes are committed atomically. Writes outside the session workspace and OS temp require user approval for this call.","parameters":{"type":"object","properties":{
            "path":{"type":"string","description":"Path of the file to edit."},
            "edits":{"type":"array","description":"Non-overlapping text replacements to apply to the original file.","items":{"type":"object","properties":{
                "oldText":{"type":"string","description":"Text to match exactly once in the original file."},
                "newText":{"type":"string","description":"Replacement text; an empty string deletes the matched text."}
            },"required":["oldText","newText"],"additionalProperties":false}}
        },"required":["path","edits"],"additionalProperties":false}}},
        {"type":"function","function":{"name":SHELL_TOOL,"description":shell_description,"parameters":{"type":"object","properties":{
            "command":{"type":"string","description":"Shell command or script to execute."},
            "background":{"type":"boolean","default":false,"description":"Run in the background and return a job ID immediately."},
            "timeout":{"type":"number","exclusiveMinimum":0,"default":60,"description":"Maximum execution time in seconds."}
        },"required":["command"],"additionalProperties":false}}},
        {"type":"function","function":{"name":"mcp","description":"Discover and call configured MCP tools; an empty request returns connection status. Choose at most one action: connect, search, describe, or tool. Search, list and describe load selected schemas as directly callable model tools. Do not automatically retry failed calls.","parameters":{"type":"object","properties":{
            "server":{"type":"string","description":"Server name to scope discovery or tool lookup. Used alone, lists that server's tools."},
            "connect":{"type":"string","description":"Name of the server to connect to."},
            "search":{"type":"string","description":"Text to search for in tool names and descriptions."},
            "describe":{"type":"string","description":"Name of the tool whose schema to load, optionally qualified as server:tool."},
            "tool":{"type":"string","description":"Name of the tool to call, optionally qualified as server:tool."},
            "args":{"type":"object","description":"Arguments to pass to the selected tool."},
            "limit":{"type":"integer","minimum":1,"maximum":100,"description":"Maximum number of tools to return when listing or searching."}
        },"additionalProperties":false}}}
    ]);
    for declaration in declarations.as_array_mut().unwrap() {
        let function = &mut declaration["function"];
        if matches!(
            function["name"].as_str(),
            Some("write" | "edit" | "bash" | "pwsh")
        ) {
            function["parameters"]["properties"]["sandbox_permissions"] = json!({"type":"string", "enum":["danger-full-access"], "description":"Request user approval to run this exact operation once without the write sandbox. Supply justification too. Never automatically repeat a failed command: inspect partial side effects first."});
            function["parameters"]["properties"]["justification"] = json!({"type":"string", "minLength":1, "maxLength":4000, "description":"Why this operation needs writes outside the workspace/private shell temp. Required with sandbox_permissions."});
        }
    }
    declarations
        .as_array_mut()
        .unwrap()
        .push(search::declaration());
    declarations
        .as_array_mut()
        .unwrap()
        .push(exec::declaration());
    declarations
        .as_array_mut()
        .unwrap()
        .extend(super::service::background::declarations());
    declarations
}
pub fn validate(name: &str, args: &Value) -> Result<()> {
    match name {
        "read" => {
            let a: ReadArgs = serde_json::from_value(args.clone())?;
            ensure!(
                !a.path.is_empty() && a.offset != Some(0) && a.limit != Some(0),
                "Invalid read parameters"
            );
        }
        "write" => {
            let a: WriteArgs = serde_json::from_value(args.clone())?;
            ensure!(!a.path.is_empty(), "Path is empty");
        }
        "edit" => {
            let a: EditArgs = serde_json::from_value(args.clone())?;
            ensure!(
                !a.path.is_empty()
                    && !a.edits.is_empty()
                    && a.edits.iter().all(|e| !e.old_text.is_empty()),
                "Invalid edit parameters"
            );
        }
        name if name == SHELL_TOOL => {
            let a: BashArgs = serde_json::from_value(args.clone())?;
            ensure!(
                !a.command.is_empty()
                    && a.timeout
                        .is_none_or(|t| t.is_finite() && t > 0.0 && t <= 86400.0 * 365.0),
                "Invalid {name} parameters"
            );
        }
        name if super::service::background::is_tool(name) => {
            super::service::background::validate(name, args)?;
        }
        "search" => search::validate(args)?,
        "exec" => exec::validate(args)?,
        "mcp" => super::mcp::validate_args(args)?,
        name if super::web::is_tool(name) => super::web::validate(name, args)?,
        _ => bail!("Unknown tool: {name}"),
    }
    Ok(())
}
pub async fn execute(
    name: &str,
    args: Value,
    cwd: &Path,
    home: &Path,
    cancel: &CancellationToken,
    accepts_images: bool,
) -> Result<ToolOutput> {
    validate(name, &args)?;
    if matches!(name, "read" | "write" | "edit") {
        let path = resolve(args["path"].as_str().context("Missing path")?, cwd, home);
        with_file_mutation(
            &path,
            cancel,
            execute_unlocked(name, args, cwd, home, cancel, accepts_images),
        )
        .await
    } else {
        execute_unlocked(name, args, cwd, home, cancel, accepts_images).await
    }
}
/// Execute a write/edit against the canonical target verified by the service
/// under this call's file lock. Other tools and unscoped callers keep their
/// normal path resolution.
pub(super) async fn execute_verified(
    name: &str,
    args: Value,
    cwd: &Path,
    home: &Path,
    cancel: &CancellationToken,
    accepts_images: bool,
    target: Option<PathBuf>,
) -> Result<ToolOutput> {
    if let Some(target) = target {
        match name {
            "write" => return write_target(serde_json::from_value(args)?, target, cancel).await,
            "edit" => return edit_target(serde_json::from_value(args)?, target, cancel).await,
            _ => {}
        }
    }
    execute_unlocked(name, args, cwd, home, cancel, accepts_images).await
}
// The service also uses this entry point after taking a file lock and checking
// permissions under that lock. Do not acquire the same lock a second time.
pub(super) async fn execute_unlocked(
    name: &str,
    args: Value,
    cwd: &Path,
    home: &Path,
    cancel: &CancellationToken,
    accepts_images: bool,
) -> Result<ToolOutput> {
    validate(name, &args)?;
    match name {
        "read" => tokio::select! {
            _ = cancel.cancelled() => bail!("Read cancelled"),
            result = read(serde_json::from_value(args)?, cwd, home, accepts_images, cancel) => result,
        },
        "write" => write(serde_json::from_value(args)?, cwd, home, cancel).await,
        "edit" => edit(serde_json::from_value(args)?, cwd, home, cancel).await,
        "search" => search::execute(args, cwd, home, cancel).await,
        "exec" => exec::execute(args, cwd, cancel).await,
        name if name == SHELL_TOOL => {
            let args: BashArgs = serde_json::from_value(args)?;
            ensure!(
                !args.background,
                "Background shell requires the agent service"
            );
            bash(args, cwd, cancel).await
        }
        _ => bail!("Unknown tool"),
    }
}
async fn read(
    args: ReadArgs,
    cwd: &Path,
    home: &Path,
    accepts_images: bool,
    cancel: &CancellationToken,
) -> Result<ToolOutput> {
    let path = resolve(&args.path, cwd, home);
    let metadata = tokio::fs::metadata(&path).await?;
    if metadata.is_dir() {
        return discovery::read_directory(
            &path,
            args.offset.unwrap_or(1),
            args.limit.unwrap_or(TEXT_LINE_LIMIT).min(TEXT_LINE_LIMIT),
            cancel,
        )
        .await;
    }
    ensure!(
        metadata.is_file(),
        "Read only supports regular files or directories"
    );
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
            file.metadata().await?.len() <= 10 * 1024 * 1024,
            "Image exceeds 10 MiB; resize it first"
        );
        let mut bytes = header[..count].to_vec();
        file.take(10 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .await?;
        ensure!(
            bytes.len() <= 10 * 1024 * 1024,
            "Image exceeds 10 MiB; resize it first"
        );
        use base64::Engine;
        let data = base64::engine::general_purpose::STANDARD.encode(bytes);
        return Ok(ToolOutput {
            line_ranges: vec![],
            text: format!("Image: {}", path.display()),
            images: vec![
                json!({"type":"image_url","image_url":{"url":format!("data:{};base64,{data}",kind.mime_type())}}),
            ],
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
        if lines >= limit {
            // Completing an explicitly requested page is not truncation. Only
            // the default/clamped safety cap needs a notice when data remains.
            // Do not read or validate a line outside the requested range.
            if args
                .limit
                .is_none_or(|requested| requested > TEXT_LINE_LIMIT)
                && !reader.fill_buf().await?.is_empty()
            {
                truncation_reason = Some("500-line safety limit");
            }
            break;
        }
        // Limit a single line too: read_until alone can allocate gigabytes for a binary/one-line file.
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
            // Lossy decoding can expand invalid UTF-8; bound the text the model
            // actually receives, not just the raw bytes read from disk.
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
            // Skip long lines in bounded chunks.
            loop {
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
    let file_preview = (lines > 0).then(|| crate::protocol::FilePreview::Content {
        text: output.clone(),
        start_line: offset,
    });
    if let Some(reason) = truncation_reason {
        output.push_str(&format!(
            "\n[Output truncated. Reached the {reason}. Continue with offset={}.]",
            offset + lines
        ));
    }
    if output.is_empty() {
        output = "[Empty file or offset beyond end of file]".into();
    }
    Ok(ToolOutput {
        text: output,
        line_ranges: if lines > 0 {
            vec![(offset, offset + lines - 1)]
        } else {
            vec![]
        },
        file_preview,
        ..ToolOutput::default()
    })
}
/// Serialize built-in accesses to one canonical path, including reads, so readers
/// cannot observe an in-flight write. Missing ancestors and dangling symlinks use
/// the same resolution as permissions. Hard links and external writers are not
/// covered; batch call order is enforced separately by the service coordinator.
static FILE_MUTATIONS: LazyLock<Mutex<HashMap<PathBuf, Weak<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
pub(super) async fn lock_file(
    path: &Path,
    cancel: &CancellationToken,
) -> Result<tokio::sync::OwnedMutexGuard<()>> {
    ensure!(!cancel.is_cancelled(), "File access cancelled");
    let key = super::paths::canonical(path)?;
    let lock = {
        // No user operation runs under this registry mutex. Recover its mapping
        // after poisoning without discarding locks still held by other callers.
        let mut queues = FILE_MUTATIONS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        queues.retain(|_, queue| queue.strong_count() > 0);
        // Missing Windows names have no on-disk casing yet. Scan this small
        // live registry so case-equivalent spellings share a queue as well.
        match queues
            .iter()
            .find(|(path, _)| super::file_identity::same_queue(path, &key))
            .and_then(|(_, queue)| Weak::upgrade(queue))
        {
            Some(lock) => lock,
            None => {
                let lock = Arc::new(tokio::sync::Mutex::new(()));
                queues.insert(key.clone(), Arc::downgrade(&lock));
                lock
            }
        }
    };
    let guard = tokio::select! {
        biased;
        _ = cancel.cancelled() => bail!("File access cancelled"),
        guard = lock.lock_owned() => guard,
    };
    ensure!(
        super::file_identity::same_destination(&super::paths::canonical(path)?, &key),
        "File target changed while waiting for its lock"
    );
    Ok(guard)
}
pub async fn with_file_mutation<T>(
    path: &Path,
    cancel: &CancellationToken,
    operation: impl Future<Output = Result<T>>,
) -> Result<T> {
    let _guard = lock_file(path, cancel).await?;
    ensure!(!cancel.is_cancelled(), "File access cancelled");
    // Once the operation starts, it owns its cancellation boundaries. In-flight
    // filesystem writes must be awaited even after cancellation.
    operation.await
}
async fn write(
    args: WriteArgs,
    cwd: &Path,
    home: &Path,
    cancel: &CancellationToken,
) -> Result<ToolOutput> {
    let path = resolve(&args.path, cwd, home);
    write_target(args, path, cancel).await
}
/// Write to the exact canonical target that permission checks verified under the
/// file lock. Re-resolving the model-provided path here would follow a symlink
/// retargeted between the check and the open.
async fn write_target(
    args: WriteArgs,
    path: PathBuf,
    cancel: &CancellationToken,
) -> Result<ToolOutput> {
    let bytes = args.content.len();
    let content = args.content;
    replace_file(path, content.clone(), cancel.clone()).await?;
    Ok(ToolOutput {
        text: format!("Wrote {} bytes to {}", bytes, args.path),
        file_preview: Some(crate::protocol::FilePreview::Content {
            text: content,
            start_line: 1,
        }),
        ..ToolOutput::default()
    })
}
async fn edit(
    args: EditArgs,
    cwd: &Path,
    home: &Path,
    cancel: &CancellationToken,
) -> Result<ToolOutput> {
    let path = resolve(&args.path, cwd, home);
    edit_target(args, path, cancel).await
}
/// Read and replace the verified canonical target, not a freshly resolved path.
async fn edit_target(
    args: EditArgs,
    path: PathBuf,
    cancel: &CancellationToken,
) -> Result<ToolOutput> {
    ensure!(!cancel.is_cancelled(), "Edit cancelled");
    ensure!(
        tokio::fs::metadata(&path).await?.len() <= 16 * 1024 * 1024,
        "File exceeds 16 MiB edit limit"
    );
    let original = tokio::fs::read_to_string(&path).await?;
    ensure!(!cancel.is_cancelled(), "Edit cancelled");
    // Match either LF or CRLF spellings, but keep original byte offsets for the
    // actual replacement. Unmatched text (including BOMs) is never normalized.
    let normalized = original.replace("\r\n", "\n");
    let mut replacements = Vec::with_capacity(args.edits.len());
    for replacement in &args.edits {
        let old = replacement.old_text.replace("\r\n", "\n");
        let start = normalized
            .find(&old)
            .context("Could not find exact oldText")?;
        // Search from the next character, not the end of the first match:
        // overlapping occurrences (such as 'aa' in 'aaa') are ambiguous too.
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
        replacements.windows(2).all(|p| p[0].1 <= p[1].0),
        "Replacements overlap"
    );
    // Ranges refer to the original file, just like the exact replacements.
    // A trailing newline belongs to the preceding line, not the next one.
    let line_ranges = replacements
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
    replace_file(path, output.clone(), cancel.clone()).await?;
    let clean_path = args
        .path
        .strip_prefix("./")
        .unwrap_or(&args.path)
        .trim_start_matches('/');
    let diff_text = if original == output {
        String::new()
    } else {
        similar::TextDiff::from_lines(&original, &output)
            .unified_diff()
            .header(&format!("a/{clean_path}"), &format!("b/{clean_path}"))
            .to_string()
    };
    Ok(ToolOutput {
        text: format!(
            "Successfully replaced {} block(s) in {}",
            replacements.len(),
            args.path
        ),
        line_ranges,
        file_preview: Some(crate::protocol::FilePreview::Diff { text: diff_text }),
        ..ToolOutput::default()
    })
}
/// Translate an LF-normalized byte boundary back to the original text. A
/// boundary at a normalized newline points to the start of the original CRLF.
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
    // Follow the matched block's first newline, then the surrounding line, not
    // an unrelated CRLF elsewhere in a mixed-ending file.
    let crlf = |text: &str| text.find('\n').map(|at| text[..at].ends_with('\r'));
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
/// Symlinks keep pointing at the target; hard-link aliases keep the old inode.
/// The caller holds the canonical-path lock until this blocking worker finishes.
fn commit_file(
    path: &Path,
    cancel: &CancellationToken,
    write: impl FnOnce(&mut std::fs::File) -> Result<()>,
) -> Result<()> {
    ensure!(!cancel.is_cancelled(), "File write cancelled");
    let target = super::paths::canonical(path)?;
    let parent = target.parent().context("Missing file parent")?;
    std::fs::create_dir_all(parent)?;
    let permissions = match std::fs::metadata(&target) {
        Ok(metadata) => {
            ensure!(metadata.is_file(), "Write only supports regular files");
            ensure!(!metadata.permissions().readonly(), "File is read-only");
            // Renaming only requires directory permission. Check file write
            // permission too, without truncating or modifying the old inode.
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
        // Match ordinary file creation (0666 & !umask), not tempfile's 0600.
        builder.permissions(std::fs::Permissions::from_mode(0o666));
    }
    #[cfg(windows)]
    let mut stage = if permissions.is_some() {
        windows::stage_with_dacl(&builder, parent, &target)?
    } else {
        builder.tempfile_in(parent)?
    };
    #[cfg(not(windows))]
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

struct OutputBuffer {
    tail: VecDeque<u8>,
    bytes: usize,
    lines: usize,
    file: tokio::fs::File,
    path: tempfile::TempPath,
}
impl OutputBuffer {
    fn new() -> Result<Self> {
        let temporary = tempfile::Builder::new()
            .prefix("sparrow-shell-")
            .suffix(".log")
            .tempfile()?;
        let (file, path) = temporary.into_parts();
        Ok(Self {
            tail: VecDeque::with_capacity(TEXT_OUTPUT_LIMIT),
            bytes: 0,
            lines: 0,
            file: tokio::fs::File::from_std(file),
            path,
        })
    }
    async fn append(&mut self, bytes: &[u8]) -> Result<()> {
        self.file.write_all(bytes).await?;
        self.bytes += bytes.len();
        self.lines += bytes.iter().filter(|b| **b == b'\n').count();
        self.tail.extend(bytes);
        while self.tail.len() > TEXT_OUTPUT_LIMIT {
            self.tail.pop_front();
        }
        let mut lines = self.tail.iter().filter(|b| **b == b'\n').count();
        while lines > TEXT_LINE_LIMIT {
            if self.tail.pop_front() == Some(b'\n') {
                lines -= 1;
            }
        }
        Ok(())
    }
    async fn finish(mut self) -> Result<String> {
        self.file.flush().await?;
        let original_tail = self.tail.len();
        let mut output = String::from_utf8_lossy(&self.tail.make_contiguous()[..]).into_owned();
        if self.bytes > original_tail || output.len() > TEXT_OUTPUT_LIMIT {
            // Reserve room for the log path after decoding: invalid UTF-8 can
            // expand, and a byte-limited raw tail may start inside a character.
            let mut start = output.len().saturating_sub(TEXT_OUTPUT_LIMIT - 512);
            while !output.is_char_boundary(start) {
                start += 1;
            }
            output.replace_range(..start, "");
            let path = self.path.keep()?;
            output.push_str(&format!(
                "\n[Output truncated. Full output: {}]",
                path.display()
            ));
        }
        Ok(output)
    }
}
fn shell_command(tool: &str, script: &str) -> Command {
    let mut command = Command::new(tool);
    if tool == "pwsh" {
        command.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"]);
        // pwsh defaults to UTF-8; also encode its native-command pipes as UTF-8.
        // Console setters can fail without an attached console (e.g. ACP), and
        // stdin is null, so do not require Console.InputEncoding to be writable.
        // Promote cmdlet errors to failures rather than returning a false success.
        command.arg(format!(
            "$ErrorActionPreference = 'Stop'; $OutputEncoding = [System.Text.UTF8Encoding]::new($false); try {{ [Console]::OutputEncoding = $OutputEncoding }} catch {{}}; {script}"
        ));
    } else {
        command.args(["-c", script]);
    }
    command
}

// Both shell tools share output bounds, deadlines and cancellation handling.
async fn bash(args: BashArgs, cwd: &Path, cancel: &CancellationToken) -> Result<ToolOutput> {
    let processes = ChildProcesses::current();
    let _build_slot = processes.shell_slot(&args.command, cancel).await?;
    run_command(
        shell_command(SHELL_TOOL, &args.command),
        args.timeout_duration(),
        cwd,
        cancel,
        SHELL_TOOL,
    )
    .await
}

/// Shared sandbox, process ownership, output and exit-code handling for shell
/// scripts and direct argv execution. Configure the sandbox before spawning.
async fn run_command(
    mut command: Command,
    timeout: Duration,
    cwd: &Path,
    cancel: &CancellationToken,
    label: &str,
) -> Result<ToolOutput> {
    ensure!(!cancel.is_cancelled(), "Command cancelled before start");
    command.current_dir(cwd);
    let (_sandbox, confined) = super::sandbox::configure_shell(&mut command, cwd)?;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    isolate_command(&mut command);
    let mut child = command
        .spawn()
        .with_context(|| format!("Cannot start {label}"))?;
    let mut group =
        Some(ChildProcesses::current().register(child.id().context("Missing shell process ID")?)?);
    let mut stdout = child.stdout.take().context("Missing stdout")?;
    let mut stderr = child.stderr.take().context("Missing stderr")?;
    let mut output = OutputBuffer::new()?;
    let mut out_buffer = [0u8; 8192];
    let mut err_buffer = [0u8; 8192];
    let mut out_done = false;
    let mut err_done = false;
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);
    let mut stopped = None;
    while !out_done || !err_done {
        tokio::select! {
            _ = cancel.cancelled() => { stopped = Some("Command cancelled"); break; }
            _ = &mut deadline => { stopped = Some("Command timed out"); break; }
            result = stdout.read(&mut out_buffer), if !out_done => { let n = result?; out_done = n == 0; output.append(&out_buffer[..n]).await?; }
            result = stderr.read(&mut err_buffer), if !err_done => { let n = result?; err_done = n == 0; output.append(&err_buffer[..n]).await?; }
        }
    }
    let status = if stopped.is_some() {
        drop(group.take());
        let _ = child.kill().await;
        child.wait().await?
    } else {
        tokio::select! {
            status = child.wait() => status?,
            _ = cancel.cancelled() => { drop(group.take()); let _ = child.kill().await; stopped = Some("Command cancelled"); child.wait().await? },
            _ = &mut deadline => { drop(group.take()); let _ = child.kill().await; stopped = Some("Command timed out"); child.wait().await? },
        }
    };
    // Do not retain a reaped PID across subsequent asynchronous disk operations.
    drop(group.take());
    let no_output = output.bytes == 0;
    let mut text = output.finish().await?;
    if let Some(reason) = stopped {
        text.push_str(&format!("\n{reason}"));
    } else if !status.success() {
        if no_output {
            text.push_str("[No stdout or stderr was produced]");
        }
        text.push_str(&format!("\nCommand exited with {status}"));
    }
    let failed = stopped.is_some() || !status.success();
    if failed && confined {
        text.push_str("\n[sandbox: workspace-write; writes outside the workspace/private temp are denied. If escalation is necessary, inspect partial side effects, then request this exact operation once with sandbox_permissions: danger-full-access and justification.]");
    }
    Ok(ToolOutput {
        text,
        is_error: failed,
        structured: failed.then(|| json!({
            "errorCode": match stopped { Some("Command cancelled") => "command_cancelled", Some(_) => "command_timeout", None => "command_exit" },
            "exitCode": status.code(), "retryable": false, "emptyOutput": no_output,
            "nextAction": "Inspect the command's exit code and state before rerunning. A nonzero exit may mean no search matches or failed validation; it is not permission to suppress errors or repeat side effects.",
        })),
        ..ToolOutput::default()
    })
}
pub fn truncate(mut text: String) -> String {
    let line_end = text
        .match_indices('\n')
        .nth(LINE_LIMIT)
        .map(|(offset, _)| offset)
        .unwrap_or(text.len());
    let mut end = line_end.min(OUTPUT_LIMIT).min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    if end < text.len() {
        text.truncate(end);
        text.push_str("\n[Output truncated]");
    }
    text
}
#[cfg(test)]
mod file_tests;
#[cfg(test)]
mod preview_tests;

#[cfg(test)]
mod regression_tests;

#[cfg(all(test, unix))]
mod tty_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn read_discovers_paths_without_shell_or_opening_child_contents() {
        let root = tempfile::tempdir().unwrap();
        tokio::fs::write(root.path().join("b.rs"), "PRIVATE_BODY")
            .await
            .unwrap();
        tokio::fs::create_dir(root.path().join("a")).await.unwrap();
        let result = execute(
            "read",
            json!({"path":".","limit":1}),
            root.path(),
            root.path(),
            &CancellationToken::new(),
            false,
        )
        .await
        .unwrap();
        assert!(!result.is_error);
        assert!(result.line_ranges.is_empty());
        assert!(result.file_preview.is_none());
        let page: Value = serde_json::from_str(&result.text).unwrap();
        assert_eq!(page["entries"][0]["name"], "a");
        assert_eq!(page["entries"][0]["type"], "dir");
        assert_eq!(page["nextOffset"], 2);
        let result = execute(
            "read",
            json!({"path":".","offset":2}),
            root.path(),
            root.path(),
            &CancellationToken::new(),
            false,
        )
        .await
        .unwrap();
        assert!(!result.text.contains("PRIVATE_BODY"));
        assert!(result.text.contains("b.rs"));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn empty_nonzero_shell_result_preserves_exit_code_and_recovery_context() {
        let root = tempfile::tempdir().unwrap();
        let result = bash(
            BashArgs {
                command: "exit 1".into(),
                background: false,
                timeout: Some(2.0),
            },
            root.path(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(result.is_error);
        assert!(result.text.contains("No stdout or stderr"));
        let details = result.structured.unwrap();
        assert_eq!(details["errorCode"], "command_exit");
        assert_eq!(details["exitCode"], 1);
        assert_eq!(details["emptyOutput"], true);
        assert_eq!(details["retryable"], false);
    }

    #[test]
    fn cached_catalogs_are_deeply_isolated_between_sessions() {
        let original = definitions();
        let mut worker = definitions();
        let collab = worker
            .iter_mut()
            .find(|tool| tool.name == "agent_collab")
            .unwrap();
        collab.description = "worker-only description".into();
        collab.parameters["oneOf"] = json!([]);
        assert_ne!(worker, original);
        assert_eq!(definitions(), original);
    }

    #[tokio::test]
    async fn file_mutations_serialize_one_path() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("counter");
        tokio::fs::write(&path, "0").await.unwrap();
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let mut tasks = vec![];
        for _ in 0..16 {
            let path = path.clone();
            let active = active.clone();
            let peak = peak.clone();
            tasks.push(tokio::spawn(async move {
                let target = path.clone();
                with_file_mutation(&path, &CancellationToken::new(), async move {
                    peak.fetch_max(active.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                    let counter: u64 = tokio::fs::read_to_string(&target)
                        .await
                        .unwrap()
                        .trim()
                        .parse()
                        .unwrap();
                    tokio::task::yield_now().await;
                    tokio::fs::write(&target, (counter + 1).to_string())
                        .await
                        .unwrap();
                    active.fetch_sub(1, Ordering::SeqCst);
                    Ok(())
                })
                .await
                .unwrap();
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        assert_eq!(peak.load(Ordering::SeqCst), 1);
        assert_eq!(tokio::fs::read_to_string(&path).await.unwrap(), "16");
    }
    #[cfg(windows)]
    #[tokio::test]
    async fn windows_missing_case_aliases_wait_on_the_same_file_queue() {
        let root = tempfile::tempdir().unwrap();
        for (first, alias) in [("Foo.txt", "foo.txt"), ("Ä.txt", "ä.txt")] {
            let path = root.path().join(first);
            let alias = root.path().join(alias);
            let cancel = CancellationToken::new();
            let held = lock_file(&path, &cancel).await.unwrap();
            let waiting = lock_file(&alias, &cancel);
            tokio::pin!(waiting);
            assert!(
                tokio::time::timeout(Duration::from_millis(50), &mut waiting)
                    .await
                    .is_err()
            );
            std::fs::write(&path, "created while waiting").unwrap();
            drop(held);
            let _guard = tokio::time::timeout(Duration::from_secs(5), waiting)
                .await
                .unwrap()
                .unwrap();
        }
    }

    #[tokio::test]
    async fn file_mutations_do_not_serialize_other_paths() {
        let root = tempfile::tempdir().unwrap();
        let ping = Arc::new(tokio::sync::Notify::new());
        let pong = Arc::new(tokio::sync::Notify::new());
        let first = tokio::spawn({
            let (ping, pong) = (ping.clone(), pong.clone());
            let path = root.path().join("left");
            async move {
                with_file_mutation(&path, &CancellationToken::new(), async move {
                    ping.notify_one();
                    pong.notified().await;
                    Ok(())
                })
                .await
            }
        });
        let second = tokio::spawn({
            let (ping, pong) = (ping.clone(), pong.clone());
            let path = root.path().join("right");
            async move {
                with_file_mutation(&path, &CancellationToken::new(), async move {
                    pong.notify_one();
                    ping.notified().await;
                    Ok(())
                })
                .await
            }
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            first.await.unwrap().unwrap();
            second.await.unwrap().unwrap();
        })
        .await
        .expect("mutations of different files must not wait for each other");
    }
    #[tokio::test]
    async fn write_waits_for_the_path_queue() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("queued.txt");
        tokio::fs::write(&path, "start").await.unwrap();
        let held = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let holder = tokio::spawn({
            let (held, release) = (held.clone(), release.clone());
            let path = path.clone();
            async move {
                with_file_mutation(&path, &CancellationToken::new(), async move {
                    held.notify_one();
                    release.notified().await;
                    Ok(())
                })
                .await
                .unwrap();
            }
        });
        held.notified().await;
        let blocked = tokio::time::timeout(
            Duration::from_millis(200),
            execute(
                "write",
                json!({"path":"queued.txt","content":"written"}),
                root.path(),
                root.path(),
                &CancellationToken::new(),
                false,
            ),
        )
        .await;
        assert!(blocked.is_err(), "write must wait for the path queue");
        assert_eq!(tokio::fs::read_to_string(&path).await.unwrap(), "start");
        release.notify_one();
        holder.await.unwrap();
        execute(
            "write",
            json!({"path":"queued.txt","content":"written"}),
            root.path(),
            root.path(),
            &CancellationToken::new(),
            false,
        )
        .await
        .unwrap();
        assert_eq!(tokio::fs::read_to_string(&path).await.unwrap(), "written");
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn new_file_aliases_share_the_same_lock_before_and_after_creation() {
        let root = tempfile::tempdir().unwrap();
        tokio::fs::create_dir(root.path().join("real"))
            .await
            .unwrap();
        std::os::unix::fs::symlink("real", root.path().join("alias")).unwrap();
        std::os::unix::fs::symlink("real/nested/file", root.path().join("dangling")).unwrap();
        let path = root.path().join("real/nested/file");
        let cancel = CancellationToken::new();
        let guard = lock_file(&path, &cancel).await.unwrap();
        for exists in [false, true] {
            if exists {
                tokio::fs::create_dir_all(path.parent().unwrap())
                    .await
                    .unwrap();
                tokio::fs::write(&path, "created").await.unwrap();
            }
            for alias in ["alias/nested/file", "dangling", "real/./nested/file"] {
                let alias = root.path().join(alias);
                let mut waiting = Box::pin(lock_file(&alias, &cancel));
                assert!(futures_util::poll!(waiting.as_mut()).is_pending());
            }
        }
        drop(guard);
        lock_file(&root.path().join("dangling"), &cancel)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn poisoned_registry_recovers_without_discarding_a_held_file_lock() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("file");
        let cancel = CancellationToken::new();
        let guard = lock_file(&path, &cancel).await.unwrap();
        assert!(
            std::panic::catch_unwind(|| {
                let _queues = FILE_MUTATIONS
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                panic!("simulate registry poisoning");
            })
            .is_err()
        );
        let mut waiting = Box::pin(lock_file(&path, &cancel));
        assert!(futures_util::poll!(waiting.as_mut()).is_pending());
        drop(guard);
        waiting.await.unwrap();
        FILE_MUTATIONS.clear_poison();
    }

    #[tokio::test]
    async fn queued_file_tools_cancel_without_waiting_for_the_holder() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("queued");
        tokio::fs::write(&path, "original").await.unwrap();
        let holder_cancel = CancellationToken::new();
        let guard = lock_file(&path, &holder_cancel).await.unwrap();
        for (name, args) in [
            ("read", json!({"path":"queued"})),
            ("write", json!({"path":"queued","content":"changed"})),
            (
                "edit",
                json!({"path":"queued","edits":[{"oldText":"original","newText":"changed"}]}),
            ),
        ] {
            let cancel = CancellationToken::new();
            let mut waiting = Box::pin(execute(
                name,
                args,
                root.path(),
                root.path(),
                &cancel,
                false,
            ));
            assert!(futures_util::poll!(waiting.as_mut()).is_pending());
            cancel.cancel();
            let error = tokio::time::timeout(Duration::from_secs(1), waiting)
                .await
                .unwrap()
                .err()
                .unwrap();
            assert!(error.to_string().contains("cancelled"));
            assert_eq!(tokio::fs::read_to_string(&path).await.unwrap(), "original");
        }
        drop(guard);
    }

    #[tokio::test]
    async fn already_cancelled_file_tools_do_not_access_or_mutate_the_file() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("file");
        tokio::fs::write(&path, "original").await.unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();
        for (name, args) in [
            ("read", json!({"path":"file"})),
            ("write", json!({"path":"file","content":"changed"})),
            (
                "edit",
                json!({"path":"file","edits":[{"oldText":"original","newText":"changed"}]}),
            ),
        ] {
            assert!(
                execute(name, args, root.path(), root.path(), &cancel, false)
                    .await
                    .err()
                    .unwrap()
                    .to_string()
                    .contains("cancelled")
            );
            assert_eq!(tokio::fs::read_to_string(&path).await.unwrap(), "original");
        }
    }

    #[tokio::test]
    async fn started_file_operation_finishes_even_after_cancellation() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("file");
        let cancel = CancellationToken::new();
        let finish = tokio::sync::Notify::new();
        let mut operation = Box::pin(with_file_mutation(&path, &cancel, async {
            finish.notified().await;
            tokio::fs::write(&path, "complete").await?;
            Ok(())
        }));
        assert!(futures_util::poll!(operation.as_mut()).is_pending());
        cancel.cancel();
        assert!(futures_util::poll!(operation.as_mut()).is_pending());
        finish.notify_one();
        operation.await.unwrap();
        assert_eq!(tokio::fs::read_to_string(&path).await.unwrap(), "complete");
    }

    #[tokio::test]
    async fn read_waits_for_a_file_mutation_to_finish() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("file");
        tokio::fs::write(&path, "before").await.unwrap();
        let cancel = CancellationToken::new();
        let guard = lock_file(&path, &cancel).await.unwrap();
        let mut reader = Box::pin(execute(
            "read",
            json!({"path":"file"}),
            root.path(),
            root.path(),
            &cancel,
            false,
        ));
        assert!(futures_util::poll!(reader.as_mut()).is_pending());
        tokio::fs::write(&path, "after").await.unwrap();
        drop(guard);
        assert_eq!(reader.await.unwrap().text, "after");
    }

    #[tokio::test]
    async fn read_line_ranges_report_only_returned_lines() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("file");
        tokio::fs::write(&path, "one\ntwo\nthree").await.unwrap();
        for (args, expected) in [
            (json!({"path":"file"}), vec![(1, 3)]),
            (json!({"path":"file", "offset":2, "limit":1}), vec![(2, 2)]),
            (
                json!({"path":"file", "offset":2, "limit":100}),
                vec![(2, 3)],
            ),
            (json!({"path":"file", "offset":4}), vec![]),
        ] {
            let output = execute(
                "read",
                args,
                root.path(),
                root.path(),
                &CancellationToken::new(),
                false,
            )
            .await
            .unwrap();
            assert_eq!(output.line_ranges, expected);
        }
        for (text, expected) in [
            (String::new(), vec![]),
            (
                "x\n".repeat(TEXT_LINE_LIMIT + 1),
                vec![(1, TEXT_LINE_LIMIT)],
            ),
            (
                format!("short\n{}", "x".repeat(TEXT_OUTPUT_LIMIT)),
                vec![(1, 1)],
            ),
            ("x".repeat(TEXT_OUTPUT_LIMIT + 1), vec![]),
        ] {
            tokio::fs::write(&path, text).await.unwrap();
            let output = execute(
                "read",
                json!({"path":"file"}),
                root.path(),
                root.path(),
                &CancellationToken::new(),
                false,
            )
            .await
            .unwrap();
            assert_eq!(output.line_ranges, expected);
        }
    }

    #[tokio::test]
    async fn edit_line_ranges_use_original_lines_with_unicode_bom_and_crlf() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("file");
        tokio::fs::write(&path, "\u{feff}首行\r\nsecond\r\n\r\nfourth\r\ntail")
            .await
            .unwrap();
        let output = execute(
            "edit",
            json!({"path":"file","edits":[
                {"oldText":"tail","newText":""},
                {"oldText":"首行","newText":"new\nextra\nlines"},
                {"oldText":"second\r\n\r\nfourth\r\n","newText":"replacement\n"}
            ]}),
            root.path(),
            root.path(),
            &CancellationToken::new(),
            false,
        )
        .await
        .unwrap();
        assert_eq!(output.line_ranges, vec![(1, 1), (2, 4), (5, 5)]);
        assert_eq!(
            tokio::fs::read_to_string(&path).await.unwrap(),
            "\u{feff}new\r\nextra\r\nlines\r\nreplacement\r\n"
        );
    }

    #[tokio::test]
    async fn edit_line_ranges_count_blank_lines_before_a_trailing_newline() {
        let root = tempfile::tempdir().unwrap();
        tokio::fs::write(root.path().join("file"), "one\n\nthree\n")
            .await
            .unwrap();
        let output = execute(
            "edit",
            json!({"path":"file","edits":[{"oldText":"one\n\n","newText":""}]}),
            root.path(),
            root.path(),
            &CancellationToken::new(),
            false,
        )
        .await
        .unwrap();
        assert_eq!(output.line_ranges, vec![(1, 2)]);
    }

    #[tokio::test]
    async fn edit_is_transactional_and_uses_original_offsets() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("file");
        tokio::fs::write(&path, "one\r\ntwo\r\n").await.unwrap();
        let args = json!({"path":"file","edits":[{"oldText":"one","newText":"longer"},{"oldText":"two","newText":"last"}]});
        execute(
            "edit",
            args,
            root.path(),
            root.path(),
            &CancellationToken::new(),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            tokio::fs::read_to_string(&path).await.unwrap(),
            "longer\r\nlast\r\n"
        );
        let args = json!({"path":"file","edits":[{"oldText":"longer","newText":"changed"},{"oldText":"missing","newText":"bad"}]});
        assert!(
            execute(
                "edit",
                args,
                root.path(),
                root.path(),
                &CancellationToken::new(),
                false
            )
            .await
            .is_err()
        );
        assert_eq!(
            tokio::fs::read_to_string(&path).await.unwrap(),
            "longer\r\nlast\r\n"
        );
    }
    #[tokio::test]
    async fn edit_rejects_overlapping_matches_without_changing_the_file() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("file");
        for (content, old) in [
            ("aaa", "aa"),
            ("abababa", "ababa"),
            ("中中中", "中中"),
            ("🦀🦀🦀", "🦀🦀"),
            ("aa middle aa", "aa"),
        ] {
            let original = format!("\u{feff}valid\r\n{content}\r\n");
            tokio::fs::write(&path, original.as_bytes()).await.unwrap();
            let result = execute(
                "edit",
                json!({"path":"file","edits":[{"oldText":"valid","newText":"changed"},{"oldText":old,"newText":"b"}]}),
                root.path(),
                root.path(),
                &CancellationToken::new(),
                false,
            )
            .await;
            assert!(result.is_err(), "{content}: {old}");
            assert_eq!(tokio::fs::read(&path).await.unwrap(), original.as_bytes());
        }
        tokio::fs::write(&path, "中🦀结尾").await.unwrap();
        execute(
            "edit",
            json!({"path":"file","edits":[{"oldText":"中🦀","newText":"首部"}]}),
            root.path(),
            root.path(),
            &CancellationToken::new(),
            false,
        )
        .await
        .unwrap();
        assert_eq!(tokio::fs::read_to_string(&path).await.unwrap(), "首部结尾");
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn file_tools_follow_symlinks_before_parent_segments() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        tokio::fs::create_dir(outside.path().join("child"))
            .await
            .unwrap();
        tokio::fs::write(outside.path().join("file"), "outside")
            .await
            .unwrap();
        tokio::fs::write(root.path().join("file"), "inside")
            .await
            .unwrap();
        std::os::unix::fs::symlink(outside.path().join("child"), root.path().join("link")).unwrap();
        let cancel = CancellationToken::new();
        let output = execute(
            "read",
            json!({"path":"link/../file"}),
            root.path(),
            root.path(),
            &cancel,
            false,
        )
        .await
        .unwrap();
        assert_eq!(output.text, "outside");
        execute(
            "edit",
            json!({"path":"link/../file","edits":[{"oldText":"outside","newText":"edited"}]}),
            root.path(),
            root.path(),
            &cancel,
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            tokio::fs::read_to_string(outside.path().join("file"))
                .await
                .unwrap(),
            "edited"
        );
        execute(
            "write",
            json!({"path":"link/../new","content":"created"}),
            root.path(),
            root.path(),
            &cancel,
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            tokio::fs::read_to_string(outside.path().join("new"))
                .await
                .unwrap(),
            "created"
        );
        assert!(!root.path().join("new").exists());
        assert_eq!(
            tokio::fs::read_to_string(root.path().join("file"))
                .await
                .unwrap(),
            "inside"
        );
    }
    #[tokio::test]
    async fn read_bounds_single_long_lines() {
        let root = tempfile::tempdir().unwrap();
        tokio::fs::write(root.path().join("file"), vec![b'x'; 100000])
            .await
            .unwrap();
        let result = execute(
            "read",
            json!({"path":"file"}),
            root.path(),
            root.path(),
            &CancellationToken::new(),
            false,
        )
        .await
        .unwrap();
        assert!(result.text.len() < TEXT_OUTPUT_LIMIT + 200);
        assert!(result.text.contains("exceeds 16 KiB"));
    }
    #[tokio::test]
    async fn truncated_shell_output_keeps_private_full_log_path() {
        let root = tempfile::tempdir().unwrap();
        let result = bash(
            BashArgs {
                command: if cfg!(windows) {
                    "[Console]::Write(('x' * 100000))"
                } else {
                    "printf '%*s' 100000 ''"
                }
                .into(),
                background: false,
                timeout: Some(2.0),
            },
            root.path(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(!result.is_error);
        assert!(result.text.len() < TEXT_OUTPUT_LIMIT);
        let path = result
            .text
            .split("Full output: ")
            .nth(1)
            .unwrap()
            .trim_end_matches(']');
        let metadata = std::fs::metadata(path).unwrap();
        assert_eq!(metadata.len(), 100000);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        }
        std::fs::rename(path, root.path().join("output.log")).unwrap();
    }
    #[test]
    fn shell_defaults_to_sixty_seconds_and_accepts_explicit_overrides() {
        for args in [
            json!({"command":"true"}),
            json!({"command":"true","timeout":null}),
        ] {
            validate(SHELL_TOOL, &args).unwrap();
            let args: BashArgs = serde_json::from_value(args).unwrap();
            assert_eq!(args.timeout_duration(), Duration::from_secs(60));
        }
        for seconds in [0.05, 120.0] {
            let args = json!({"command":"true","timeout":seconds});
            validate(SHELL_TOOL, &args).unwrap();
            let args: BashArgs = serde_json::from_value(args).unwrap();
            assert_eq!(args.timeout_duration(), Duration::from_secs_f64(seconds));
        }
        for seconds in [0.0, -1.0, 86400.0 * 366.0] {
            assert!(validate(SHELL_TOOL, &json!({"command":"true","timeout":seconds})).is_err());
        }
    }
    #[test]
    fn only_the_platform_shell_is_available() {
        let other = if cfg!(windows) { "bash" } else { "pwsh" };
        let definitions = definitions();
        assert!(definitions.iter().any(|tool| tool.name == SHELL_TOOL));
        assert!(!definitions.iter().any(|tool| tool.name == other));
        validate(
            SHELL_TOOL,
            &json!({"command":"echo hello","background":true}),
        )
        .unwrap();
        assert!(validate(other, &json!({"command":"echo hello"})).is_err());
        for args in [
            json!({"command":""}),
            json!({"command":"echo hello","background":"yes"}),
            json!({"command":"echo hello","unexpected":true}),
        ] {
            assert!(validate(SHELL_TOOL, &args).is_err());
        }
    }

    #[test]
    fn shell_command_preserves_scripts_without_host_shell_interpolation() {
        let script = "Write-Output '中文'; Write-Output \"$env:USERPROFILE\"";
        let pwsh = shell_command("pwsh", script);
        let args: Vec<_> = pwsh
            .as_std()
            .get_args()
            .map(|arg| arg.to_str().unwrap())
            .collect();
        assert_eq!(pwsh.as_std().get_program(), "pwsh");
        assert_eq!(
            &args[..4],
            &["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"]
        );
        assert!(args[4].ends_with(script));
        assert!(args[4].contains("$OutputEncoding = [System.Text.UTF8Encoding]"));
        assert!(!args[4].contains("InputEncoding"));
        assert!(args[4].contains("$ErrorActionPreference = 'Stop'"));
        let bash = shell_command("bash", script);
        assert_eq!(
            bash.as_std().get_args().collect::<Vec<_>>(),
            vec!["-c", script]
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn pwsh_output_errors_and_timeout() {
        let root = tempfile::tempdir().unwrap();
        for (command, timeout, expected, is_error) in [
            (
                "Write-Output '你好 PowerShell'",
                10.0,
                "你好 PowerShell",
                false,
            ),
            ("Write-Output hello; exit 2", 10.0, "hello", true),
            ("Write-Error 'failure'", 10.0, "failure", true),
            ("Start-Sleep -Seconds 30", 0.1, "timed out", true),
        ] {
            let result = execute(
                SHELL_TOOL,
                json!({"command":command,"timeout":timeout}),
                root.path(),
                root.path(),
                &CancellationToken::new(),
                false,
            )
            .await
            .unwrap();
            assert!(result.text.contains(expected), "{}", result.text);
            assert_eq!(result.is_error, is_error);
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn pwsh_cancellation_stops_a_running_command() {
        let root = tempfile::tempdir().unwrap();
        let cancel = CancellationToken::new();
        let operation = execute(
            SHELL_TOOL,
            json!({"command":"Set-Content ready ok; Start-Sleep -Seconds 30"}),
            root.path(),
            root.path(),
            &cancel,
            false,
        );
        let stop = async {
            tokio::time::timeout(Duration::from_secs(10), async {
                while !root.path().join("ready").exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            cancel.cancel();
        };
        let (result, _) = tokio::time::timeout(Duration::from_secs(15), async {
            tokio::join!(operation, stop)
        })
        .await
        .unwrap();
        let result = result.unwrap();
        assert!(result.is_error);
        assert!(result.text.contains("Command cancelled"));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn bash_timeout_and_exit_status() {
        let root = tempfile::tempdir().unwrap();
        let result = bash(
            BashArgs {
                command: "printf hello; exit 2".into(),
                background: false,
                timeout: Some(2.0),
            },
            root.path(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(result.is_error && result.text.contains("hello"));
        let start = std::time::Instant::now();
        let result = bash(
            BashArgs {
                command: "sleep 30 & wait".into(),
                background: false,
                timeout: Some(0.05),
            },
            root.path(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(result.is_error && result.text.contains("timed out"));
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
