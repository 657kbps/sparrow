mod acp;
mod core;
mod logging;
mod paths;
mod protocol;
mod runtime;
mod ui;

use logging::{Level, log};
use serde_json::json;
use std::{io::Write, process::ExitCode};

// The terminal may already be hung up. Diagnostics must never panic and bypass
// cleanup (or trigger a second panic in the terminal-restoration hook).
fn diagnostic(message: impl std::fmt::Display) {
    let _ = writeln!(std::io::stderr().lock(), "{message}");
}

fn main() -> ExitCode {
    #[cfg(windows)]
    match core::sandbox::run_helper() {
        Ok(Some(code)) => std::process::exit(code),
        Ok(None) => {}
        Err(error) => {
            diagnostic(format_args!("SANDBOX_UNAVAILABLE: {error:#}"));
            return ExitCode::FAILURE;
        }
    }
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        // Tokio's Windows child pipes each occupy a blocking worker while idle.
        // Four workers deadlock persistence/ACP once two shells run concurrently.
        // Use Tokio's normal pool budget there; Unix pipes are nonblocking.
        .max_blocking_threads(if cfg!(windows) { 512 } else { 4 })
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            diagnostic(format_args!("Cannot start Sparrow runtime: {error}"));
            return ExitCode::FAILURE;
        }
    };
    let code = runtime.block_on(run());
    // Async shutdown already handles resource cleanup. Abandoned blocking I/O
    // cannot be aborted and must not add another wait to UI exit.
    runtime.shutdown_timeout(std::time::Duration::ZERO);
    code
}

async fn run() -> ExitCode {
    if std::env::args_os()
        .skip(1)
        .eq([std::ffi::OsString::from(ui::CLIPBOARD_HELPER_ARG)])
    {
        return ui::run_clipboard_helper();
    }
    if let Err(error) = logging::initialize() {
        diagnostic(format_args!("Cannot initialize Sparrow logging: {error:#}"));
        return ExitCode::FAILURE;
    }
    std::panic::set_hook(Box::new(|info| {
        log(
            Level::Error,
            "Sparrow panic",
            json!({"error": info.to_string()}),
        );
    }));
    log(Level::Info, "Sparrow starting", logging::startup_fields());
    let result = runtime::run().await;
    let code = match result {
        Ok(()) => {
            log(Level::Info, "Sparrow stopped", json!({}));
            ExitCode::SUCCESS
        }
        Err(error) => {
            if let Some(cli) = error.downcast_ref::<clap::Error>() {
                log(
                    if cli.use_stderr() {
                        Level::Warn
                    } else {
                        Level::Info
                    },
                    "CLI finished",
                    json!({"kind": format!("{:?}", cli.kind()), "exitCode": cli.exit_code()}),
                );
                let _ = cli.print();
                ExitCode::from(cli.exit_code() as u8)
            } else {
                log(
                    Level::Error,
                    "Sparrow failed",
                    json!({"error": format!("{error:#}")}),
                );
                // Terminal restoration has already finished. This is a user diagnostic, not a log sink.
                diagnostic(format_args!("Sparrow: {error:#}"));
                ExitCode::FAILURE
            }
        }
    };
    if let Err(error) = logging::finish() {
        diagnostic(format_args!("{error:#}"));
        return ExitCode::FAILURE;
    }
    code
}
