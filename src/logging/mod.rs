mod redaction;

use redaction::{redact_text, sanitize};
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
        let message = redact_text(message, &state.secrets);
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

pub(crate) fn initialize() -> Result<PathBuf> {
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

/// Shared log API: optional diagnostic fields are flattened into plain-text key=value pairs.
pub(crate) fn log(level: Level, message: &str, fields: Value) {
    if let Some(logger) = LOGGER.get()
        && logger.enabled(&Metadata::builder().target("sparrow").level(level).build())
    {
        logger.write(level, message, fields);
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

/// Keep every cause for diagnostics, using the same secret redaction as log fields.
pub(crate) fn error(error: &anyhow::Error) -> String {
    redact(&format!("{error:#}"))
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
