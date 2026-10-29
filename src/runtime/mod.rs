mod exit_hint;
mod login;
mod options;
mod setup;
mod setup_config;
mod setup_presets;
pub(crate) mod signals;
mod worker;
use crate::{
    core::{Operation, Response, Service, config},
    ui::{self, App, Command},
};
use anyhow::{Context, Result};
use clap::Parser;
pub(crate) use options::Options;
use tokio::sync::mpsc;
pub(crate) use worker::run_worker;

async fn run_mcp_auth(home: &std::path::Path, action: &options::McpAction) -> Result<()> {
    use std::io::Write;
    let manager = crate::core::mcp::Manager::load_with_servers(
        home,
        &std::env::current_dir()?,
        tokio::sync::watch::channel(0).0,
        &std::collections::BTreeMap::new(),
    )
    .await?;
    match action {
        options::McpAction::Login { server, no_browser } => {
            manager.login(server, |url| {
                let _ = writeln!(std::io::stderr().lock(), "Open this URL to authorize Sparrow for MCP server {server}:\n{url}\nWaiting for the browser callback (five-minute timeout; Ctrl+C cancels).");
                if !no_browser && open::that_detached(url).is_err() {
                    let _ = writeln!(std::io::stderr().lock(), "Cannot open browser; open the URL above manually.");
                }
            }).await?;
            let _ = writeln!(
                std::io::stderr().lock(),
                "MCP login successful for {server}. Reconnect the server in Sparrow to use the new credentials."
            );
        }
        options::McpAction::Logout { server } => {
            manager.logout(server).await?;
            let _ = writeln!(
                std::io::stderr().lock(),
                "Local MCP credentials removed for {server}. Remote tokens were not revoked."
            );
        }
    }
    Ok(())
}

pub(crate) async fn run() -> Result<()> {
    let options = Options::try_parse()?;
    #[cfg(windows)]
    if let Some(options::Subcommands::RepairWindowsSandbox { path }) = &options.command {
        let path = path.clone();
        let backup =
            tokio::task::spawn_blocking(move || crate::core::sandbox::repair_legacy(&path))
                .await??;
        use std::io::Write;
        writeln!(
            std::io::stdout().lock(),
            "Legacy sandbox permissions repaired. Previous descriptor saved to {}",
            backup.display()
        )?;
        return Ok(());
    }
    if let Some(options::Subcommands::Inspect {
        path,
        offset,
        limit,
        pattern,
    }) = &options.command
    {
        let (path, offset, limit, pattern) =
            (path.clone(), *offset, usize::from(*limit), pattern.clone());
        let result = tokio::task::spawn_blocking(move || {
            crate::core::session::inspect(&path, offset, limit, pattern.as_deref())
        })
        .await??;
        use std::io::Write;
        let mut stdout = std::io::stdout().lock();
        serde_json::to_writer_pretty(&mut stdout, &result)?;
        writeln!(stdout)?;
        return Ok(());
    }
    let home = config::home()?;
    // Subscribe before filesystem I/O: configuration reads can block (for
    // example on a FIFO or disconnected mount), just like service initialization.
    let mut signals = signals::ShutdownSignals::new()?;
    if let Some(options::Subcommands::Mcp { action }) = &options.command {
        return tokio::select! {
            biased;
            _ = signals.recv() => Ok(()),
            result = run_mcp_auth(&home, action) => result,
        };
    }
    let (needs_setup, pending) = tokio::select! {
        biased;
        _ = signals.recv() => return Ok(()),
        result = async {
            let needed = setup_config::needed(&home).await?;
            let pending = setup_config::pending_manual(&home).await?;
            Ok::<_, anyhow::Error>((needed, pending))
        } => result?,
    };
    if let Some(provider) = pending {
        anyhow::bail!(
            "Provider {provider:?} needs model configuration. Open {}, complete providers[{provider:?}].models, then restart Sparrow",
            home.join(".config/sparrow/models.json").display()
        );
    }
    if options.acp {
        anyhow::ensure!(
            !needs_setup,
            "Sparrow is not configured. Run sparrow in an interactive terminal first, or create ~/.config/sparrow/models.json before using --acp"
        );
        return crate::acp::run(home).await;
    }
    if needs_setup {
        let outcome = tokio::select! {
            biased;
            _ = signals.recv() => setup::Outcome::Cancelled,
            result = setup::run(&home) => result?,
        };
        match outcome {
            setup::Outcome::Ready => {}
            setup::Outcome::Cancelled => return Ok(()),
            setup::Outcome::Manual { path, provider } => {
                use std::io::Write;
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "Provider settings saved. Open {} and complete providers[{provider:?}].models.\nAdd a model object such as:\n  {{\"id\":\"YOUR_MODEL_ID\",\"name\":\"YOUR_MODEL_ID\",\"reasoning\":false,\"contextWindow\":32768,\"maxTokens\":4096}}\nAdjust the token limits and reasoning flag for your model.\nRestart Sparrow after editing; no session has been started.",
                    path.display()
                );
                return Ok(());
            }
        }
    }
    let service = Service::new(home, std::env::current_dir()?)?;
    let operation = match options.resume_id().filter(|_| !needs_setup) {
        Some(id) => Operation::InitializeSession(id.to_owned()),
        None => Operation::Initialize {
            resume: !needs_setup && options.resume_session(),
        },
    };
    let initialized = tokio::select! {
        biased;
        _ = signals.recv() => None,
        result = service.execute(operation) => Some(result),
    };
    let initial = match initialized {
        Some(Ok(Response::State(state))) => *state,
        Some(Ok(_)) => unreachable!(),
        result => {
            worker::shutdown(&service).await;
            return match result {
                None => Ok(()),
                Some(Err(error)) => Err(error).context("Cannot initialize agent; check ~/.config/sparrow/{config,models,mcp}.json (omit --resume to start a new session)"),
                _ => unreachable!(),
            };
        }
    };
    let (commands, command_rx) = mpsc::channel(8);
    // Only one pending snapshot; slow rendering cannot accumulate copies of the transcript.
    let (updates_tx, mut updates) = mpsc::channel(1);
    let worker = tokio::spawn(run_worker(service.clone(), command_rx, updates_tx));
    let mut app = App::new(initial);
    let result = tokio::select! {
        biased;
        _ = signals.recv() => Ok(()),
        result = ui::run(&mut app, &commands, &mut updates) => result,
    };
    // Dropping the UI future restores terminal modes even on signals (including
    // while suspended). Closing its channels wakes the worker's bounded cleanup.
    drop(updates);
    let _ = commands.try_send(Command::Exit);
    drop(commands);
    let worker_result = worker.await.context("Core worker failed");
    // The UI future (including its terminal guard) has been dropped. Write to
    // the normal screen, and tolerate a terminal that was closed on exit.
    let session_id = service.try_resume_session_id().unwrap_or_else(|_| {
        // A pending session switch can make the UI's old snapshot stale.
        exit_hint::session_id(&app.state)
            .filter(|_| !app.busy())
            .map(str::to_owned)
    });
    let _ = exit_hint::write(&mut std::io::stdout().lock(), session_id.as_deref());
    worker_result?;
    result
}
