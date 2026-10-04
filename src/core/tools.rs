use super::permissions::resolve;
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::VecDeque, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
};
use tokio_util::sync::CancellationToken;

pub const OUTPUT_LIMIT: usize = 50 * 1024;
const LINE_LIMIT: usize = 2000;
#[derive(Default)]
pub struct ToolOutput {
    pub text: String,
    pub images: Vec<Value>,
    pub is_error: bool,
}
impl ToolOutput {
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
}
impl BashArgs {
    fn timeout_duration(&self) -> Duration {
        Duration::from_secs_f64(self.timeout.unwrap_or(60.0))
    }
}
pub fn declarations() -> Value {
    json!([
        {"type":"function","function":{"name":"read","description":"Read text (first 2000 lines/50 KiB) or an image. Use offset (1-based) and limit to continue large files.","parameters":{"type":"object","properties":{"path":{"type":"string"},"offset":{"type":"integer","minimum":1},"limit":{"type":"integer","minimum":1}},"required":["path"],"additionalProperties":false}}},
        {"type":"function","function":{"name":"write","description":"Create or overwrite a UTF-8 file. Creates parent directories.","parameters":{"type":"object","properties":{"path":{"type":"string"},"content":{"type":"string"}},"required":["path","content"],"additionalProperties":false}}},
        {"type":"function","function":{"name":"edit","description":"Apply unique, exact, non-overlapping replacements to the original file. Use a single edits array for multiple changes.","parameters":{"type":"object","properties":{"path":{"type":"string"},"edits":{"type":"array","items":{"type":"object","properties":{"oldText":{"type":"string"},"newText":{"type":"string"}},"required":["oldText","newText"],"additionalProperties":false}}},"required":["path","edits"],"additionalProperties":false}}},
        {"type":"function","function":{"name":"bash","description":"Run bash in the project directory. Default timeout is 60 seconds; override with timeout in seconds. Output retains last 2000 lines/50 KiB; full truncated output saved on disk. Cancellation terminates the process group.","parameters":{"type":"object","properties":{"command":{"type":"string"},"timeout":{"type":"number","exclusiveMinimum":0,"default":60}},"required":["command"],"additionalProperties":false}}},
        {"type":"function","function":{"name":"mcp","description":"MCP gateway: {} status; {server} lists tools; {connect} connects; {search,server?} searches; {describe,server?} shows schema; {tool,server?,args} calls. Names are server:tool. Do not automatically retry failed calls.","parameters":{"type":"object","properties":{"server":{"type":"string"},"connect":{"type":"string"},"search":{"type":"string"},"describe":{"type":"string"},"tool":{"type":"string"},"args":{"type":"object"},"limit":{"type":"integer","minimum":1,"maximum":100}},"additionalProperties":false}}}
    ])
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
        "bash" => {
            let a: BashArgs = serde_json::from_value(args.clone())?;
            ensure!(
                !a.command.is_empty()
                    && a.timeout
                        .is_none_or(|t| t.is_finite() && t > 0.0 && t <= 86400.0 * 365.0),
                "Invalid bash parameters"
            );
        }
        "mcp" => super::mcp::validate_args(args)?,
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
    match name {
        "read" => tokio::select! {
            _ = cancel.cancelled() => bail!("Read cancelled"),
            result = read(serde_json::from_value(args)?, cwd, home, accepts_images) => result,
        },
        "write" => write(serde_json::from_value(args)?, cwd, home).await,
        "edit" => edit(serde_json::from_value(args)?, cwd, home).await,
        "bash" => bash(serde_json::from_value(args)?, cwd, cancel).await,
        _ => bail!("Unknown tool"),
    }
}
async fn read(args: ReadArgs, cwd: &Path, home: &Path, accepts_images: bool) -> Result<ToolOutput> {
    let path = resolve(&args.path, cwd, home);
    ensure!(
        tokio::fs::metadata(&path).await?.is_file(),
        "Read only supports regular files"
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
            text: format!("Image: {}", path.display()),
            images: vec![
                json!({"type":"image_url","image_url":{"url":format!("data:{};base64,{data}",kind.mime_type())}}),
            ],
            is_error: false,
        });
    }
    drop(file);
    let mut reader = BufReader::new(tokio::fs::File::open(&path).await?);
    let offset = args.offset.unwrap_or(1);
    let limit = args.limit.unwrap_or(LINE_LIMIT).min(LINE_LIMIT);
    let mut line_number = 1;
    let mut lines = 0;
    let mut output = String::new();
    let mut buffer = Vec::with_capacity(4096);
    let mut truncated = false;
    loop {
        // Limit a single line too: read_until alone can allocate gigabytes for a binary/one-line file.
        buffer.clear();
        let read = (&mut reader)
            .take((OUTPUT_LIMIT + 1) as u64)
            .read_until(b'\n', &mut buffer)
            .await?;
        if read == 0 {
            break;
        }
        ensure!(!buffer.contains(&0), "Cannot read binary file as text");
        if line_number >= offset {
            if buffer.len() > OUTPUT_LIMIT && output.is_empty() {
                return Ok(ToolOutput::text(format!(
                    "Line {line_number} exceeds 50 KiB. Use bash to inspect this long line in smaller chunks."
                )));
            }
            if lines >= limit || output.len() + buffer.len() > OUTPUT_LIMIT {
                truncated = true;
                break;
            }
            output.push_str(&String::from_utf8_lossy(&buffer));
            lines += 1;
        } else if buffer.len() > OUTPUT_LIMIT && !buffer.ends_with(b"\n") {
            // Skip long lines in bounded chunks.
            loop {
                buffer.clear();
                if (&mut reader)
                    .take((OUTPUT_LIMIT + 1) as u64)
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
    if truncated {
        output.push_str(&format!(
            "\n[Output truncated. Continue with offset={}.]",
            offset + lines
        ));
    }
    if output.is_empty() {
        output = "[Empty file or offset beyond end of file]".into();
    }
    Ok(ToolOutput::text(output))
}
async fn write(args: WriteArgs, cwd: &Path, home: &Path) -> Result<ToolOutput> {
    let path = resolve(&args.path, cwd, home);
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::write(&path, args.content.as_bytes()).await?;
    Ok(ToolOutput::text(format!(
        "Wrote {} bytes to {}",
        args.content.len(),
        args.path
    )))
}
async fn edit(args: EditArgs, cwd: &Path, home: &Path) -> Result<ToolOutput> {
    let path = resolve(&args.path, cwd, home);
    ensure!(
        tokio::fs::metadata(&path).await?.len() <= 16 * 1024 * 1024,
        "File exceeds 16 MiB edit limit"
    );
    let original = tokio::fs::read_to_string(&path).await?;
    let crlf = original.contains("\r\n");
    let bom = original.starts_with('\u{feff}');
    let original = original
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n");
    let mut replacements = Vec::with_capacity(args.edits.len());
    for replacement in &args.edits {
        let old = replacement.old_text.replace("\r\n", "\n");
        let new = replacement.new_text.replace("\r\n", "\n");
        let start = original
            .find(&old)
            .context("Could not find exact oldText")?;
        // Search from the next character, not the end of the first match:
        // overlapping occurrences (such as 'aa' in 'aaa') are ambiguous too.
        let next = start + old.chars().next().context("oldText is empty")?.len_utf8();
        ensure!(
            !original[next..].contains(&old),
            "oldText matches more than once; provide more context"
        );
        replacements.push((start, start + old.len(), new));
    }
    replacements.sort_by_key(|(start, _, _)| *start);
    ensure!(
        replacements.windows(2).all(|p| p[0].1 <= p[1].0),
        "Replacements overlap"
    );
    let mut output = String::with_capacity(original.len());
    if bom {
        output.push('\u{feff}');
    }
    let mut cursor = 0;
    for (start, end, new) in &replacements {
        output.push_str(&original[cursor..*start]);
        output.push_str(new);
        cursor = *end;
    }
    output.push_str(&original[cursor..]);
    if crlf {
        output = output.replace('\n', "\r\n");
    }
    // All validation is complete before mutating the file. Preserve its permissions and symlink.
    tokio::fs::write(&path, output).await?;
    Ok(ToolOutput::text(format!(
        "Successfully replaced {} block(s) in {}",
        replacements.len(),
        args.path
    )))
}
struct ProcessGroup {
    pid: Option<u32>,
}
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.pid {
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
    }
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
            .prefix("sparrow-bash-")
            .suffix(".log")
            .tempfile()?;
        let (file, path) = temporary.into_parts();
        Ok(Self {
            tail: VecDeque::with_capacity(OUTPUT_LIMIT),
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
        while self.tail.len() > OUTPUT_LIMIT {
            self.tail.pop_front();
        }
        let mut lines = self.tail.iter().filter(|b| **b == b'\n').count();
        while lines > LINE_LIMIT {
            if self.tail.pop_front() == Some(b'\n') {
                lines -= 1;
            }
        }
        Ok(())
    }
    async fn finish(mut self) -> Result<String> {
        self.file.flush().await?;
        let original_tail = self.tail.len();
        if self.bytes > original_tail {
            while self.tail.len() > OUTPUT_LIMIT - 512 {
                self.tail.pop_front();
            }
        }
        let mut output = String::from_utf8_lossy(&self.tail.make_contiguous()[..]).into_owned();
        if self.bytes > original_tail {
            let path = self.path.keep()?;
            output.push_str(&format!(
                "\n[Output truncated. Full output: {}]",
                path.display()
            ));
        }
        Ok(output)
    }
}
async fn bash(args: BashArgs, cwd: &Path, cancel: &CancellationToken) -> Result<ToolOutput> {
    let mut command = Command::new("bash");
    command
        .arg("-c")
        .arg(&args.command)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command.spawn().context("Cannot start bash")?;
    let mut group = Some(ProcessGroup { pid: child.id() });
    let mut stdout = child.stdout.take().context("Missing stdout")?;
    let mut stderr = child.stderr.take().context("Missing stderr")?;
    let mut output = OutputBuffer::new()?;
    let mut out_buffer = [0u8; 8192];
    let mut err_buffer = [0u8; 8192];
    let mut out_done = false;
    let mut err_done = false;
    let deadline = tokio::time::sleep(args.timeout_duration());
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
    let mut text = output.finish().await?;
    if let Some(reason) = stopped {
        text.push_str(&format!("\n{reason}"));
    } else if !status.success() {
        text.push_str(&format!("\nCommand exited with {status}"));
    }
    Ok(ToolOutput {
        text,
        is_error: stopped.is_some() || !status.success(),
        images: vec![],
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
#[path = "tools_regression_test.rs"]
mod regression_tests;

#[cfg(test)]
mod tests {
    use super::*;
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
        assert!(result.text.len() < OUTPUT_LIMIT + 200);
        assert!(result.text.contains("exceeds 50 KiB"));
    }
    #[tokio::test]
    async fn truncated_bash_output_keeps_private_full_log_path() {
        let root = tempfile::tempdir().unwrap();
        let result = bash(
            BashArgs {
                command: "printf '%*s' 100000 ''".into(),
                timeout: Some(2.0),
            },
            root.path(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(!result.is_error);
        assert!(result.text.len() < OUTPUT_LIMIT);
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
    fn bash_defaults_to_sixty_seconds_and_accepts_explicit_overrides() {
        for args in [
            json!({"command":"true"}),
            json!({"command":"true","timeout":null}),
        ] {
            validate("bash", &args).unwrap();
            let args: BashArgs = serde_json::from_value(args).unwrap();
            assert_eq!(args.timeout_duration(), Duration::from_secs(60));
        }
        for seconds in [0.05, 120.0] {
            let args = json!({"command":"true","timeout":seconds});
            validate("bash", &args).unwrap();
            let args: BashArgs = serde_json::from_value(args).unwrap();
            assert_eq!(args.timeout_duration(), Duration::from_secs_f64(seconds));
        }
        for seconds in [0.0, -1.0, 86400.0 * 366.0] {
            assert!(validate("bash", &json!({"command":"true","timeout":seconds})).is_err());
        }
    }
    #[tokio::test]
    async fn bash_timeout_and_exit_status() {
        let root = tempfile::tempdir().unwrap();
        let result = bash(
            BashArgs {
                command: "printf hello; exit 2".into(),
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
