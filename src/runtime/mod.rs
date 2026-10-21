mod login;
mod options;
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

pub(crate) async fn run() -> Result<()> {
    let options = Options::try_parse()?;
    if options.acp {
        return crate::acp::run(config::home()?).await;
    }
    // Tools run in their own sessions and will not receive the terminal's
    // SIGHUP. Intercept it (and external termination) before any can start.
    let mut signals = signals::ShutdownSignals::new()?;
    let service = Service::new(config::home()?, std::env::current_dir()?)?;
    let initialized = tokio::select! {
        biased;
        _ = signals.recv() => None,
        result = service.execute(Operation::Initialize {
            resume: options.resume_session(),
        }) => Some(result),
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
    let worker = tokio::spawn(run_worker(service, command_rx, updates_tx));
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
    worker.await.context("Core worker failed")?;
    result
}
