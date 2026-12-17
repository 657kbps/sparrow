mod redaction;

use redaction::{redact_text, sanitize, sanitize_text};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

use anyhow::{Context, Result, bail};
use log::{LevelFilter, Log, Metadata, Record};
use serde_json::Value;

fn single_line(text: &str) -> String {
    text.chars().flat_map(char::escape_debug).collect()
}

fn append_fields(output: &mut String, prefix: &str, value: &Value) {
    use std::fmt::Write;
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                let key = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                append_fields(output, &key, value);
            }
        }
        Value::Array(values) => {
            for (index, value) in values.iter().enumerate() {
                append_fields(output, &format!("{prefix}[{index}]"), value);
            }
        }
        _ if !prefix.is_empty() => {
            let _ = write!(output, " {}=", single_line(prefix));
            match value {
                Value::String(text) => {
                    let _ = write!(output, "{text:?}");
                }
                _ => {
                    let _ = write!(output, "{value}");
                }
            }
        }
        _ => {}
    }
}

pub(crate) use log::Level;
static LOGGER: OnceLock<FileLogger> = OnceLock::new();

struct State {
    file: File,
    secrets: Vec<String>,
    failure: Option<String>,
}

struct FileLogger {
    file: PathBuf,
    level: LevelFilter,
    state: Mutex<State>,
}

impl FileLogger {
    fn new(directory: &Path, run_id: String, level: LevelFilter) -> Result<Self> {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(directory)?;
        let file = directory.join(format!("sparrow-{run_id}-{}.log", std::process::id()));
        let mut options = OpenOptions::new();
        options.append(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        Ok(Self {
            file: file.clone(),
            level,
            state: Mutex::new(State {
                file: options.open(file)?,
                secrets: Vec::new(),
                failure: None,
            }),
        })
    }

    fn write(&self, level: Level, message: &str, fields: Value) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        let message = sanitize_text(message, &state.secrets);
        let mut details = String::new();
        append_fields(&mut details, "", &sanitize(fields, &state.secrets, 0));
        let line = format!(
            "{} {:5} sparrow[{}] {}{}\n",
            chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            level.as_str(),
            std::process::id(),
            single_line(&message),
            details
        );
        let result = state.file.write_all(line.as_bytes());
        if let Err(error) = result {
            state.failure.get_or_insert_with(|| error.to_string());
        }
    }
}

impl Log for FileLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        (metadata.target() == "sparrow" || metadata.target().starts_with("sparrow::"))
            && metadata.level() <= self.level
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        self.write(record.level(), &record.args().to_string(), Value::Null);
    }

    fn flush(&self) {
        // Unbuffered writes are already visible on disk; this is not a power-loss guarantee.
    }
}

pub(crate) fn directory() -> Result<PathBuf> {
    let directory = match std::env::var_os("SPARROW_LOG_DIR") {
        Some(path) => PathBuf::from(path),
        None => {
            let state_home = std::env::var_os("XDG_STATE_HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute());
            let state_home = match state_home {
                Some(path) => path,
                None => crate::paths::home()
                    .context("Cannot determine log home")?
                    .join(".local/state"),
            };
            state_home.join("sparrow/logs")
        }
    };
    if !directory.is_absolute() {
        bail!("SPARROW_LOG_DIR must be an absolute path");
    }
    Ok(directory)
}

pub(crate) fn initialize() -> Result<PathBuf> {
    let directory = directory()?;
    let level = std::env::var("SPARROW_LOG_LEVEL").unwrap_or_else(|_| "info".into());
    if !["debug", "info", "warn", "error"].contains(&level.as_str()) {
        bail!("Invalid SPARROW_LOG_LEVEL");
    }
    let run_id = uuid::Uuid::new_v4().to_string();
    let logger = FileLogger::new(&directory, run_id, level.parse()?)?;
    let file = logger.file.clone();
    LOGGER
        .set(logger)
        .map_err(|_| anyhow::anyhow!("Logger already initialized"))?;
    log::set_logger(LOGGER.get().expect("logger initialized"))?;
    log::set_max_level(LevelFilter::Debug);
    Ok(file)
}

tokio::task_local! {
    static OPERATION_CONTEXT: Value;
}

/// Poll an operation with content-free correlation metadata. Task-local rather
/// than thread-local: concurrent parent/worker futures must never share IDs.
/// Explicitly spawned tasks must install their own scope.
pub(crate) async fn scope<T>(fields: Value, operation: impl std::future::Future<Output = T>) -> T {
    OPERATION_CONTEXT.scope(fields, operation).await
}

fn correlated_fields(mut fields: Value) -> Value {
    if let Some(object) = fields.as_object_mut() {
        let _ = OPERATION_CONTEXT.try_with(|context| {
            if let Some(context) = context.as_object() {
                for (key, value) in context {
                    object.entry(key.clone()).or_insert_with(|| value.clone());
                }
            }
        });
    }
    fields
}

pub(crate) fn log(level: Level, message: &str, fields: Value) {
    if let Some(logger) = LOGGER.get()
        && logger.enabled(&Metadata::builder().target("sparrow").level(level).build())
    {
        logger.write(level, message, correlated_fields(fields));
    }
}

pub(crate) fn register_secret(secret: &str) {
    if let Some(logger) = LOGGER.get()
        && let Ok(mut state) = logger.state.lock()
        && !secret.is_empty()
        && !state.secrets.iter().any(|value| value == secret)
    {
        state.secrets.push(secret.to_owned());
        state
            .secrets
            .sort_by_key(|value| std::cmp::Reverse(value.len()));
    }
}

pub(crate) fn redact(text: &str) -> String {
    if let Some(logger) = LOGGER.get()
        && let Ok(state) = logger.state.lock()
    {
        redact_text(text, &state.secrets)
    } else {
        redact_text(text, &[])
    }
}

/// Render an error for user-facing diagnostics, keeping every cause.
///
/// Only known secrets are removed here: provider replies and local failure
/// details are shown to the user verbatim. That is deliberately weaker than the
/// default log policy, so anything that reaches the log file is sanitized again
/// by [`FileLogger::write`], no matter which call site produced the string.
pub(crate) fn error(error: &anyhow::Error) -> String {
    redact(&format!("{error:#}"))
}

/// Identity of the running build for the startup event.
///
/// Values come from `build.rs` and degrade to `unknown` when a build has no
/// usable metadata (git worktree, source package, wrapped compiler). They are
/// compile-time constants: no repository config, remote URL or environment dump
/// is read or recorded here.
pub(crate) fn startup_fields() -> Value {
    fn build(name: &str) -> &'static str {
        match name {
            "sha" => option_env!("SPARROW_BUILD_SHA").unwrap_or("unknown"),
            "target" => option_env!("SPARROW_BUILD_TARGET").unwrap_or("unknown"),
            "profile" => option_env!("SPARROW_BUILD_PROFILE").unwrap_or("unknown"),
            "rustc" => option_env!("SPARROW_BUILD_RUSTC").unwrap_or("unknown"),
            _ => "unknown",
        }
    }
    serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "platform": std::env::consts::OS,
        "architecture": std::env::consts::ARCH,
        "buildSha": build("sha"),
        "buildTarget": build("target"),
        "buildProfile": build("profile"),
        "rustc": build("rustc"),
    })
}

pub(crate) fn file_path() -> Option<PathBuf> {
    LOGGER.get().map(|logger| logger.file.clone())
}

pub(crate) fn finish() -> Result<()> {
    if let Some(logger) = LOGGER.get() {
        let state = logger
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("Log writer lock poisoned"))?;
        if let Some(error) = &state.failure {
            bail!("Cannot write Sparrow log file: {error}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn operation_correlation_is_isolated_across_async_tasks() {
        let capture = |id: &'static str| {
            super::scope(
                serde_json::json!({"generationId":id,"sessionId":"session"}),
                async move {
                    tokio::task::yield_now().await;
                    super::correlated_fields(serde_json::json!({"callId":"call"}))
                },
            )
        };
        let (left, right) = tokio::join!(capture("left"), capture("right"));
        assert_eq!(left["generationId"], "left");
        assert_eq!(right["generationId"], "right");
        assert_eq!(left["callId"], "call");
        assert_eq!(left["sessionId"], "session");
        assert!(
            super::correlated_fields(serde_json::json!({}))
                .get("generationId")
                .is_none()
        );
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn temporary_log_home_is_cleaned_up_on_drop_and_panic() {
        for panic in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let path = home.path().to_path_buf();
            let result = std::panic::catch_unwind(move || {
                let logger =
                    FileLogger::new(home.path(), "cleanup-test".into(), LevelFilter::Info).unwrap();
                logger.write(Level::Info, "temporary log", json!({}));
                assert!(logger.file.is_file());
                if panic {
                    panic!("test cleanup during unwinding");
                }
            });
            assert_eq!(result.is_err(), panic);
            assert!(!path.exists(), "temporary log home was not cleaned up");
        }
    }

    #[test]
    fn error_details_preserve_the_complete_cause_chain() {
        let cause = std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "Connection reset by peer",
        );
        let error = anyhow::Error::new(cause)
            .context("Failed to read model response body")
            .context("Invalid model event stream");
        assert_eq!(
            super::error(&error),
            "Invalid model event stream: Failed to read model response body: Connection reset by peer"
        );
        assert_eq!(super::error(&anyhow::anyhow!("plain error")), "plain error");
    }

    #[test]
    fn default_log_drops_echoed_bodies_but_keeps_the_cause_and_status() {
        let home = tempfile::tempdir().unwrap();
        let logger =
            FileLogger::new(home.path(), "provider-echo".into(), LevelFilter::Info).unwrap();
        // Shape of a real provider failure: a safe classification followed by the
        // upstream response body, which is a string, not structured JSON.
        let body = concat!(
            "Rig model request failed (provider_error, status=Some(400))\n",
            r#"{"error":{"message":"prompt was rejected","type":"invalid_request_error","#,
            r#""messages":[{"role":"user","content":"private question"}],"#,
            r#""authorization":"Bearer private-credential"}}"#,
        );
        let error = anyhow::anyhow!(body.to_owned())
            .context("Model generation failed")
            .context("Invalid model event stream");
        logger.write(
            Level::Error,
            "Sparrow failed",
            json!({
                "sessionId": "session-1",
                "error": super::error(&error),
                "prompt": "private" ,
            }),
        );
        let text = fs::read_to_string(&logger.file).unwrap();
        for leaked in [
            "prompt was rejected",
            "private question",
            "private-credential",
            "role",
        ] {
            assert!(!text.contains(leaked), "{leaked} leaked: {text}");
        }
        // The failure stays locatable without the body.
        for kept in [
            "ERROR sparrow[",
            "Sparrow failed",
            "Model generation failed",
            "Invalid model event stream",
            "Rig model request failed (provider_error, status=Some(400))",
            "sessionId=\"session-1\"",
        ] {
            assert!(text.contains(kept), "{kept} lost: {text}");
        }
        // User-facing rendering of the same error is unchanged.
        assert!(super::error(&error).contains("private question"));
    }

    #[test]
    fn log_messages_themselves_are_sanitized() {
        let home = tempfile::tempdir().unwrap();
        let logger = FileLogger::new(home.path(), "message".into(), LevelFilter::Info).unwrap();
        logger.write(
            Level::Warn,
            r#"upstream rejected: {"body":"raw body","prompt":"private prompt"}"#,
            json!({}),
        );
        let text = fs::read_to_string(&logger.file).unwrap();
        assert!(!text.contains("raw body") && !text.contains("private prompt"));
        assert!(text.contains("upstream rejected"));
    }

    #[test]
    fn startup_fields_identify_the_build_without_repository_data() {
        let fields = super::startup_fields();
        assert_eq!(fields["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(fields["platform"], std::env::consts::OS);
        assert_eq!(fields["architecture"], std::env::consts::ARCH);
        for key in ["buildSha", "buildTarget", "buildProfile", "rustc"] {
            let value = fields[key].as_str().unwrap();
            assert!(!value.is_empty(), "{key} is empty");
        }
        // No repository location, remote or configuration is exported.
        let rendered = fields.to_string();
        for private in ["http://", "https://", "@", ".git", "/home/", "/Users/"] {
            assert!(!rendered.contains(private), "{private} in {rendered}");
        }
    }

    #[test]
    fn filters_levels_and_external_library_logs() {
        let home = tempfile::tempdir().unwrap();
        let logger = FileLogger::new(home.path(), "filter-test".into(), LevelFilter::Info).unwrap();
        assert!(
            !logger.enabled(
                &Metadata::builder()
                    .target("sparrow")
                    .level(Level::Debug)
                    .build()
            )
        );
        assert!(
            !logger.enabled(
                &Metadata::builder()
                    .target("reqwest")
                    .level(Level::Error)
                    .build()
            )
        );
        assert!(
            logger.enabled(
                &Metadata::builder()
                    .target("sparrow")
                    .level(Level::Info)
                    .build()
            )
        );
    }

    #[test]
    fn remembers_write_failure_without_panicking_in_ui_logic() {
        let home = tempfile::tempdir().unwrap();
        let logger =
            FileLogger::new(home.path(), "write-failure".into(), LevelFilter::Info).unwrap();
        logger.state.lock().unwrap().file = File::open(&logger.file).unwrap();
        logger.write(Level::Info, "will fail", json!({}));
        assert!(logger.state.lock().unwrap().failure.is_some());
    }

    #[test]
    fn accepts_standard_log_records_and_escapes_record_injection() {
        let home = tempfile::tempdir().unwrap();
        let logger =
            FileLogger::new(home.path(), "plain-record".into(), LevelFilter::Info).unwrap();
        logger.log(
            &Record::builder()
                .target("sparrow::core")
                .level(Level::Info)
                .args(format_args!("ordinary log record"))
                .build(),
        );
        logger.write(
            Level::Warn,
            "first\nFORGED\r\x1b[31m",
            json!({
                "reason": "one\ntwo\r\x1b[31m", "key\nFORGED": "value", "tags": [true, 2]
            }),
        );
        let text = fs::read_to_string(&logger.file).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert!(
            text.lines()
                .next()
                .unwrap()
                .ends_with("ordinary log record")
        );
        assert!(text.contains("first\\nFORGED\\r\\u{1b}[31m"));
        assert!(text.contains("key\\nFORGED=\"value\""));
        assert!(text.contains("tags[0]=true tags[1]=2"));
        assert!(!text.contains('\r') && !text.contains('\x1b'));
    }
    #[test]
    fn writes_private_plain_text_logs_with_redaction() {
        let home = tempfile::tempdir().unwrap();
        let logger = FileLogger::new(home.path(), "test-run".into(), LevelFilter::Debug).unwrap();
        logger
            .state
            .lock()
            .unwrap()
            .secrets
            .push("sensitive-key".into());
        let error = anyhow::anyhow!("connection reset sensitive-key")
            .context("Failed to read model response body")
            .context("Invalid model event stream");
        logger.write(Level::Error, "failed sensitive-key", json!({"apiKey": "sensitive-key", "nested": {"token": "private"}, "error": super::error(&error), "prompt": "private input"}));
        let text = fs::read_to_string(&logger.file).unwrap();
        assert!(!text.contains("sensitive-key") && !text.contains("private"));
        assert_eq!(logger.file.extension().unwrap(), "log");
        assert!(serde_json::from_str::<Value>(text.trim()).is_err());
        assert!(
            chrono::DateTime::parse_from_rfc3339(text.split_whitespace().next().unwrap()).is_ok()
        );
        assert!(text.contains(&format!(
            " ERROR sparrow[{}] failed [REDACTED]",
            std::process::id()
        )));
        assert!(text.contains("nested.token=\"[REDACTED]\""));
        assert!(text.contains("Invalid model event stream: Failed to read model response body: connection reset [REDACTED]"));
        assert!(
            !text.contains("test-run"),
            "run ID is only in the file name"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&logger.file).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
}
