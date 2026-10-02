mod logging;
mod protocol;
mod rpc;
mod runtime;
#[cfg(test)]
mod testing;
mod ui;

use logging::{Level, log};
use serde_json::json;
use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    if std::env::args_os()
        .skip(1)
        .eq([std::ffi::OsString::from(ui::CLIPBOARD_HELPER_ARG)])
    {
        return ui::run_clipboard_helper();
    }
    if let Err(error) = logging::initialize() {
        eprintln!("Cannot initialize Sparrow logging: {error:#}");
        return ExitCode::FAILURE;
    }
    std::panic::set_hook(Box::new(|info| {
        log(
            Level::Error,
            "TUI panic",
            json!({"error": info.to_string()}),
        );
    }));
    log(Level::Info, "TUI starting", json!({}));
    let result = runtime::run().await;
    let code = match result {
        Ok(()) => {
            log(Level::Info, "TUI stopped", json!({}));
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
                    "TUI failed",
                    json!({"error": format!("{error:#}")}),
                );
                // Terminal restoration has already finished. This is a user diagnostic, not a log sink.
                eprintln!("Sparrow: {error:#}");
                ExitCode::FAILURE
            }
        }
    };
    if let Err(error) = logging::finish() {
        eprintln!("{error:#}");
        return ExitCode::FAILURE;
    }
    code
}
