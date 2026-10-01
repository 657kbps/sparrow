mod options;

use anyhow::{Context, Result};
use clap::Parser;
use tokio::sync::mpsc;

use crate::{
    rpc::{CoreProcess, run_worker},
    ui::{self, App, Command},
};
pub(crate) use options::Options;

/// Thin client startup: connect to core and hand its display state to the terminal.
pub(crate) async fn run() -> Result<()> {
    let options = Options::try_parse()?;
    let mut core = CoreProcess::start(options.core_dir.as_deref()).await?;
    let initial = match core.initialize(options.resume_session()).await {
        Ok(state) => state,
        Err(error) => {
            core.stop().await;
            return Err(error).context("Cannot initialize agent; check ~/.config/sparrow/{config,models}.json and API key environment variables (omit --resume to start a new session if the saved session is broken)");
        }
    };
    let (commands, command_rx) = mpsc::channel(8);
    let (updates_tx, mut updates) = mpsc::channel(8);
    let worker = tokio::spawn(run_worker(core, command_rx, updates_tx, initial.revision));
    let mut app = App::new(initial);
    let result = ui::run(&mut app, &commands, &mut updates).await;
    // Terminal is restored before shutdown; closed updates unblock a backed-up worker.
    drop(updates);
    let _ = commands.try_send(Command::Exit);
    drop(commands);
    worker.await.context("Core worker failed")?;
    result
}
