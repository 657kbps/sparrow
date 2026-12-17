use super::process::{ChildProcesses, isolate_command};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};
use tokio_util::sync::CancellationToken;

mod feedback;
mod file;

/// Shared safety budget for structured and explicitly paged tool results.
pub const OUTPUT_LIMIT: usize = 50 * 1024;
const LINE_LIMIT: usize = 2000;
/// Shell output uses a smaller budget to avoid flooding context.
pub const TEXT_OUTPUT_LIMIT: usize = 16 * 1024;
const TEXT_LINE_LIMIT: usize = 500;
/// Idle grace after the shell exits before inherited pipes from background descendants are dropped.
const EXIT_STDIO_GRACE: Duration = Duration::from_millis(100);
/// Hard upper bound on post-exit stdio draining when a background descendant keeps writing.
const EXIT_STDIO_MAX: Duration = Duration::from_millis(500);
/// The native shell is advertised and accepted on Unix.
pub const SHELL_TOOL: &str = "bash";
#[derive(Clone, Debug, Default)]
pub struct ToolOutput {
    pub structured: Option<Value>,
    pub text: String,
    pub images: Vec<Value>,
    pub is_error: bool,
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
struct BashArgs {
    command: String,
    timeout: Option<f64>,
}
impl BashArgs {
    fn timeout_duration(&self) -> Duration {
        Duration::from_secs_f64(self.timeout.unwrap_or(60.0))
    }
}
pub fn definitions() -> Vec<super::registry::Declaration> {
    // Built-in schemas are immutable. Cache them for projection/token estimates
    // and return deep clones to keep per-session catalogs isolated.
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
    let shell_description = "Run shell commands in the session workspace. By default, reads are unrestricted and writes are confined to the workspace, `/tmp`, and configured sandbox writable roots. For necessary outside writes, request one-call escalation with sandbox_permissions and justification; never blindly replay a command after partial failure. Output retains last 500 lines/16 KiB; full truncated output saved on disk. Prefer targeted queries and bounded output. Cancellation stops the command.";
    let mut declarations = json!([
        {"type":"function","function":{"name":"read","description":"Read text (first 500 lines/16 KiB by default; use offset and limit for later lines) or an image file (PNG, JPEG, GIF, WebP). Directories are not supported; list files with bash.","parameters":{"type":"object","properties":{
            "path":{"type":"string","description":"Path of the file to read."},
            "offset":{"type":"integer","minimum":1,"description":"1-based starting line number for text files."},
            "limit":{"type":"integer","minimum":1,"description":"Maximum number of lines to return (capped at 500)."}
        },"required":["path"],"additionalProperties":false}}},
        {"type":"function","function":{"name":"write","description":"Create or overwrite a regular file atomically. Prefer edit for modifying existing files. Writes outside the workspace, `/tmp`, and configured writable roots require user approval.","parameters":{"type":"object","properties":{
            "path":{"type":"string","description":"Path of the file to create or replace."},
            "content":{"type":"string","description":"Complete file contents to write."}
        },"required":["path","content"],"additionalProperties":false}}},
        {"type":"function","function":{"name":"edit","description":"Apply exact, non-overlapping text replacements to an existing file (LF/CRLF matching supported; committed atomically). Writes outside the workspace, `/tmp`, and configured writable roots require user approval.","parameters":{"type":"object","properties":{
            "path":{"type":"string","description":"Path of the file to edit."},
            "edits":{"type":"array","minItems":1,"description":"Non-overlapping exact replacements to apply.","items":{"type":"object","properties":{
                "oldText":{"type":"string","minLength":1,"description":"Exact text occurring once in the file."},
                "newText":{"type":"string","description":"Replacement text; an empty string deletes the matched text."}
            },"required":["oldText","newText"],"additionalProperties":false}}
        },"required":["path","edits"],"additionalProperties":false}}},
        {"type":"function","function":{"name":SHELL_TOOL,"description":shell_description,"parameters":{"type":"object","properties":{
            "command":{"type":"string","description":"Shell command or script to execute."},
            "timeout":{"type":"number","exclusiveMinimum":0,"default":60,"description":"Maximum execution time in seconds."}
        },"required":["command"],"additionalProperties":false}}},
        {"type":"function","function":{"name":"mcp","description":"Discover and call configured MCP tools; an empty request returns connection status. Choose at most one action: connect, search, describe, or tool. Search (top 32 matches) and describe load selected schemas as directly callable model tools; server listing browses tools without loading them. Do not automatically retry failed calls.","parameters":{"type":"object","properties":{
            "server":{"type":"string","description":"Server name to scope discovery or tool lookup. Used alone, lists that server's tools."},
            "connect":{"type":"string","description":"Name of the server to connect to."},
            "search":{"type":"string","description":"Search terms ranked by term coverage, exact word, and name/argument/description match; each whitespace-separated term matches case-insensitively by prefix."},
            "describe":{"type":"string","description":"Name of the tool whose schema to load, optionally qualified as server:tool."},
            "tool":{"type":"string","description":"Name of the tool to call, optionally qualified as server:tool."},
            "args":{"type":"object","description":"Arguments to pass to the selected tool."},
            "limit":{"type":"integer","minimum":1,"maximum":100,"description":"Maximum number of tools returned (1-100); defaults to 8 when searching and 20 when listing."},
            "offset":{"type":"integer","minimum":0,"description":"0-based offset into matching tools for pagination."}
        },"additionalProperties":false}}}
    ]);
    for declaration in declarations.as_array_mut().unwrap() {
        let function = &mut declaration["function"];
        if matches!(
            function["name"].as_str(),
            Some("write" | "edit" | SHELL_TOOL)
        ) {
            function["parameters"]["properties"]["sandbox_permissions"] = json!({"type":"string", "enum":["danger-full-access"], "description":"Request user approval to run this exact operation once without the write sandbox. Supply justification too. Never automatically repeat a failed command: inspect partial side effects first."});
            function["parameters"]["properties"]["justification"] = json!({"type":"string", "minLength":1, "maxLength":4000, "description":"Why this operation needs writes outside the workspace, /tmp, and configured writable roots. Required with sandbox_permissions."});
        }
    }
    declarations
}
pub fn validate(name: &str, args: &Value) -> Result<()> {
    match name {
        "read" => {
            let a: file::ReadArgs = serde_json::from_value(args.clone())?;
            ensure!(
                !a.path.is_empty() && a.offset != Some(0) && a.limit != Some(0),
                "Invalid read parameters"
            );
        }
        "write" => {
            let a: file::WriteArgs = serde_json::from_value(args.clone())?;
            ensure!(!a.path.is_empty(), "Path is empty");
        }
        "edit" => {
            let a: file::EditArgs = serde_json::from_value(args.clone())?;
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
        "mcp" => super::mcp::validate_args(args)?,
        name if super::web::is_tool(name) => super::web::validate(name, args)?,
        _ => bail!("Unknown tool: {name}"),
    }
    Ok(())
}

/// Execute a write/edit against the canonical target verified by the service.
pub(super) async fn execute_verified(
    name: &str,
    args: Value,
    cwd: &Path,
    home: &Path,
    cancel: &CancellationToken,
    accepts_images: bool,
    target: Option<PathBuf>,
) -> Result<ToolOutput> {
    validate(name, &args)?;
    match name {
        "read" => {
            file::read(
                serde_json::from_value(args)?,
                cwd,
                home,
                accepts_images,
                cancel,
            )
            .await
        }
        "write" => {
            let args: file::WriteArgs = serde_json::from_value(args)?;
            let target = match target {
                Some(target) => target,
                None => super::paths::resolve(&args.path, cwd, home),
            };
            file::write_target(args, target, cancel).await
        }
        "edit" => {
            let args: file::EditArgs = serde_json::from_value(args)?;
            let target = match target {
                Some(target) => target,
                None => super::paths::resolve(&args.path, cwd, home),
            };
            file::edit_target(args, target, cancel).await
        }
        name if name == SHELL_TOOL => {
            let args: BashArgs = serde_json::from_value(args)?;
            bash(args, cwd, cancel).await
        }
        _ => bail!("Unknown tool"),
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
    command.args(["-c", script]);
    command
}

// Shell commands share output bounds, deadlines and cancellation handling.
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

fn drain_pipe(mut reader: impl tokio::io::AsyncRead + Unpin + Send + 'static) {
    tokio::spawn(async move {
        let _ = tokio::io::copy(&mut reader, &mut tokio::io::sink()).await;
    });
}

/// Process ownership, output and exit-code handling for shell scripts.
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
    let pid = child.id().context("Missing shell process ID")?;
    let mut group = Some(ChildProcesses::current().register(pid)?);
    let mut stdout = child.stdout.take().context("Missing stdout")?;
    let mut stderr = child.stderr.take().context("Missing stderr")?;
    let mut output = OutputBuffer::new()?;
    let mut out_buffer = [0u8; 8192];
    let mut err_buffer = [0u8; 8192];
    let mut out_done = false;
    let mut err_done = false;
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);
    let idle = tokio::time::sleep(Duration::ZERO);
    tokio::pin!(idle);
    let post_exit_deadline = tokio::time::sleep(Duration::ZERO);
    tokio::pin!(post_exit_deadline);
    let mut stopped = None;
    let mut status = None;
    let mut post_exit = false;
    {
        let wait = child.wait();
        tokio::pin!(wait);
        loop {
            if status.is_some() && out_done && err_done {
                break;
            }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => { stopped = Some("Command cancelled"); break; }
                _ = &mut deadline => { stopped = Some("Command timed out"); break; }
                // Bound post-exit draining even when a background descendant writes continuously.
                _ = &mut post_exit_deadline, if post_exit => { break; }
                result = &mut wait, if status.is_none() => {
                    status = Some(result?);
                    if !ChildProcesses::group_alive(pid)
                        && let Some(group) = group.take()
                    {
                        group.disarm();
                    }
                    post_exit = true;
                    let now = tokio::time::Instant::now();
                    idle.as_mut().reset(now + EXIT_STDIO_GRACE);
                    post_exit_deadline.as_mut().reset(now + EXIT_STDIO_MAX);
                }
                result = stdout.read(&mut out_buffer), if !out_done => {
                    let n = result?;
                    out_done = n == 0;
                    if n > 0 {
                        output.append(&out_buffer[..n]).await?;
                        if post_exit {
                            idle.as_mut().reset(tokio::time::Instant::now() + EXIT_STDIO_GRACE);
                        }
                    }
                }
                result = stderr.read(&mut err_buffer), if !err_done => {
                    let n = result?;
                    err_done = n == 0;
                    if n > 0 {
                        output.append(&err_buffer[..n]).await?;
                        if post_exit {
                            idle.as_mut().reset(tokio::time::Instant::now() + EXIT_STDIO_GRACE);
                        }
                    }
                }
                // A quiet inherited pipe must not keep the tool open, while
                // already-buffered pipe bytes above are drained first.
                _ = &mut idle, if post_exit => { break; }
            }
        }
    }
    let status = if stopped.is_some() {
        drop(group.take());
        match status {
            Some(status) => status,
            None => {
                let _ = child.kill().await;
                child.wait().await?
            }
        }
    } else {
        let status = status.context("Shell exited without an exit status")?;
        // Keep unclosed inherited pipes draining so background descendants do
        // not receive SIGPIPE on subsequent writes after the tool returns.
        if !out_done {
            drain_pipe(stdout);
        }
        if !err_done {
            drain_pipe(stderr);
        }
        // A normally finished shell owns nothing beyond itself: leave background descendants running.
        if let Some(group) = group.take() {
            group.release();
        }
        status
    };
    let no_output = output.bytes == 0;
    let mut text = output.finish().await?;
    let interrupted = stopped.is_some();
    if let Some(reason) = stopped {
        text.push_str(&format!("\n{reason}"));
    } else if !status.success() {
        if no_output {
            text.push_str("[No stdout or stderr was produced]");
        }
        text.push_str(&format!("\nCommand exited with {status}"));
    }
    let failed = interrupted || !status.success();
    // A stopped command failed because it was cancelled or timed out, not because
    // the write fence denied something. Escalation advice would only invite
    // repeating a command the user already stopped.
    if failed && !interrupted && confined {
        text.push_str("\n[sandbox: workspace-write; writes outside the workspace, /tmp, and configured writable roots are denied. If escalation is necessary, inspect partial side effects, then request this exact operation once with sandbox_permissions: danger-full-access and justification.]");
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
mod regression_tests;

#[cfg(all(test, unix))]
mod tty_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn empty_nonzero_shell_result_preserves_exit_code_and_recovery_context() {
        let root = tempfile::tempdir().unwrap();
        let result = bash(
            BashArgs {
                command: "exit 1".into(),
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
        let mut session = definitions();
        let shell = session
            .iter_mut()
            .find(|tool| tool.name == SHELL_TOOL)
            .unwrap();
        shell.description = "session-only description".into();
        shell.parameters["properties"]["command"]["description"] = json!("changed");
        assert_ne!(session, original);
        assert_eq!(definitions(), original);
    }

    #[tokio::test]
    async fn truncated_shell_output_keeps_private_full_log_path() {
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
        let other = "not-a-tool";
        let definitions = definitions();
        assert!(definitions.iter().any(|tool| tool.name == SHELL_TOOL));
        assert!(!definitions.iter().any(|tool| tool.name == other));
        validate(SHELL_TOOL, &json!({"command":"echo hello"})).unwrap();
        assert!(validate(other, &json!({"command":"echo hello"})).is_err());
        for args in [
            json!({"command":""}),
            json!({"command":"echo hello","unexpected":true}),
        ] {
            assert!(validate(SHELL_TOOL, &args).is_err());
        }
    }

    #[test]
    fn shell_command_preserves_scripts_without_host_shell_interpolation() {
        let script = "printf '%s' \"$HOME\"";
        let bash = shell_command("bash", script);
        assert_eq!(
            bash.as_std().get_args().collect::<Vec<_>>(),
            vec!["-c", script]
        );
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
