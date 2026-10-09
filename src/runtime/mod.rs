mod login;
mod options;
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
    let service = Service::new(config::home()?, std::env::current_dir()?)?;
    let initial = match service
        .execute(Operation::Initialize {
            resume: options.resume_session(),
        })
        .await
    {
        Ok(Response::State(state)) => *state,
        Ok(_) => unreachable!(),
        Err(error) => {
            service.close().await?;
            return Err(error).context("Cannot initialize agent; check ~/.config/sparrow/{config,models,mcp}.json (omit --resume to start a new session)");
        }
    };
    let (commands, command_rx) = mpsc::channel(8);
    // Only one pending snapshot; slow rendering cannot accumulate copies of the transcript.
    let (updates_tx, mut updates) = mpsc::channel(1);
    let worker = tokio::spawn(run_worker(service, command_rx, updates_tx));
    let mut app = App::new(initial);
    let result = ui::run(&mut app, &commands, &mut updates).await;
    drop(updates);
    let _ = commands.try_send(Command::Exit);
    drop(commands);
    worker.await.context("Core worker failed")?;
    result
}
