use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use log::{LevelFilter, Log, Metadata, Record};
use serde_json::{Value, json};

pub(crate) use log::Level;
static LOGGER: OnceLock<FileLogger> = OnceLock::new();

struct State {
    file: File,
    secrets: Vec<String>,
    failure: Option<String>,
}
struct FileLogger {
    file: PathBuf,
    directory: PathBuf,
    run_id: String,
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
        let file = directory.join(format!("tui-{run_id}-{}.jsonl", std::process::id()));
        let mut options = OpenOptions::new();
        options.append(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        Ok(Self {
            file: file.clone(),
            directory: directory.to_owned(),
            run_id,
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
        let mut message = message.to_owned();
        for secret in &state.secrets {
            message = message.replace(secret, "[REDACTED]");
        }
        let record = json!({
            "version": 1, "timestampMs": SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis(),
            "level": level.as_str().to_lowercase(), "component": "tui", "pid": std::process::id(),
            "runId": self.run_id, "message": message, "fields": sanitize(fields, &state.secrets, 0),
        });
        let result = (|| -> std::io::Result<()> {
            let mut line = serde_json::to_vec(&record)?;
            line.push(b'\n');
            state.file.write_all(&line)
        })();
        if let Err(error) = result {
            state.failure.get_or_insert_with(|| error.to_string());
        }
    }
}
impl Log for FileLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.target() == "sparrow" && metadata.level() <= self.level
    }
    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        if let Ok(value) = serde_json::from_str::<Value>(&record.args().to_string()) {
            self.write(
                record.level(),
                value["message"].as_str().unwrap_or("Log event"),
                value["fields"].clone(),
            );
        }
    }
    fn flush(&self) {
        // Unbuffered writes are already visible on disk; this is not a power-loss guarantee.
    }
}

fn sanitize(value: Value, secrets: &[String], depth: usize) -> Value {
    if depth > 8 {
        return json!("[depth limit]");
    }
    match value {
        Value::String(mut text) => {
            for secret in secrets {
                text = text.replace(secret, "[REDACTED]");
            }
            Value::String(text.chars().take(4096).collect())
        }
        Value::Array(values) => Value::Array(
            values
                .into_iter()
                .take(64)
                .map(|v| sanitize(v, secrets, depth + 1))
                .collect(),
        ),
        Value::Object(values) => Value::Object(
            values
                .into_iter()
                .take(64)
                .map(|(key, value)| {
                    let normalized = key.to_ascii_lowercase().replace(['_', '-'], "");
                    let sensitive = [
                        "apikey",
                        "token",
                        "authorization",
                        "password",
                        "secret",
                        "credentials",
                        "cookie",
                        "setcookie",
                        "config",
                        "models",
                        "headers",
                        "prompt",
                        "command",
                        "output",
                        "content",
                        "arguments",
                        "body",
                        "messages",
                        "items",
                        "state",
                        "params",
                        "payload",
                    ]
                    .contains(&normalized.as_str())
                        || ["apikey", "token", "password", "secret"]
                            .iter()
                            .any(|suffix| normalized.ends_with(suffix));
                    (
                        key,
                        if sensitive {
                            json!("[REDACTED]")
                        } else {
                            sanitize(value, secrets, depth + 1)
                        },
                    )
                })
                .collect(),
        ),
        value => value,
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
                None => dirs::home_dir()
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

/// Same level/message/fields API and JSONL record schema as core/logging/logger.ts.
pub(crate) fn log(level: Level, message: &str, fields: Value) {
    log::log!(target: "sparrow", level, "{}", json!({ "message": message, "fields": fields }));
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
pub(crate) fn context() -> Option<(PathBuf, String)> {
    LOGGER
        .get()
        .map(|logger| (logger.directory.clone(), logger.run_id.clone()))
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
    use crate::testing::TestDirectory;

    #[test]
    fn filters_levels_and_external_library_logs() {
        let home = TestDirectory::new();
        let logger = FileLogger::new(&home.0, "filter-test".into(), LevelFilter::Info).unwrap();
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
        let home = TestDirectory::new();
        let logger = FileLogger::new(&home.0, "write-failure".into(), LevelFilter::Info).unwrap();
        logger.state.lock().unwrap().file = File::open(&logger.file).unwrap();
        logger.write(Level::Info, "will fail", json!({}));
        assert!(logger.state.lock().unwrap().failure.is_some());
    }

    #[test]
    fn writes_private_jsonl_with_shared_schema_and_redaction() {
        let home = TestDirectory::new();
        let logger = FileLogger::new(&home.0, "test-run".into(), LevelFilter::Debug).unwrap();
        logger
            .state
            .lock()
            .unwrap()
            .secrets
            .push("sensitive-key".into());
        logger.write(Level::Error, "failed sensitive-key", json!({"apiKey": "sensitive-key", "nested": {"token": "private"}, "error": "sensitive-key", "prompt": "private input"}));
        let text = fs::read_to_string(&logger.file).unwrap();
        assert!(!text.contains("sensitive-key") && !text.contains("private"));
        let record: Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(record["version"], 1);
        assert_eq!(record["component"], "tui");
        assert_eq!(record["level"], "error");
        assert_eq!(record["runId"], "test-run");
        assert!(record["timestampMs"].is_u64());
        assert!(record["pid"].is_u64());
        assert_eq!(record["fields"]["nested"]["token"], "[REDACTED]");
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
