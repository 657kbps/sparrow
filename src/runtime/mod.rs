mod options;
use crate::{
    core::{Response, Service, config},
    rpc,
    ui::{self, App, Command},
};
use anyhow::{Context, Result};
use clap::Parser;
pub(crate) use options::Options;
use tokio::sync::mpsc;

pub(crate) async fn run() -> Result<()> {
    let options = Options::try_parse()?;
    let service = Service::new(config::home()?, std::env::current_dir()?)?;
    if options.rpc {
        return rpc::run(service, options.port).await;
    }
    let initial = match rpc::dispatch(&service,"agent.initialize",Some(serde_json::json!({"protocolVersion":crate::protocol::PROTOCOL_VERSION,"resume":options.resume_session()}))).await {
        Ok(Response::State(state)) => *state,
        Ok(_) => unreachable!(),
        Err(error) => { service.close().await?; return Err(error).context("Cannot initialize agent; check ~/.config/sparrow/{config,models,mcp}.json (omit --resume to start a new session)"); }
    };
    let (commands, command_rx) = mpsc::channel(8);
    // Only one pending snapshot; slow rendering cannot accumulate copies of the transcript.
    let (updates_tx, mut updates) = mpsc::channel(1);
    let worker = tokio::spawn(rpc::run_worker(service, command_rx, updates_tx));
    let mut app = App::new(initial);
    let result = ui::run(&mut app, &commands, &mut updates).await;
    drop(updates);
    let _ = commands.try_send(Command::Exit);
    drop(commands);
    worker.await.context("Core worker failed")?;
    result
}
