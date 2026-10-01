use super::CoreProcess;
use crate::{
    logging::{Level, log},
    protocol::AgentState,
    ui::{Action, Command, Update},
};
use anyhow::Result;
use serde_json::json;
use std::time::Duration;
use tokio::{sync::mpsc, time};

/// Serialize transport operations, but acknowledge commands independently of background polling.
pub(crate) async fn run_worker(
    mut core: CoreProcess,
    mut commands: mpsc::Receiver<Command>,
    updates: mpsc::Sender<Update>,
    _initial_revision: u64,
) {
    let mut interval = time::interval(Duration::from_millis(120));
    interval.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let mut last_state: Option<(String, u64)> = None;
    let mut last_error = None;
    loop {
        let command = tokio::select! {
            _ = updates.closed() => break,
            command = commands.recv() => match command { Some(Command::Exit) | None => break, command => command },
            _ = interval.tick() => None,
        };
        let (method, params, action) = match command {
            Some(Command::Prompt(text)) => {
                ("agent.prompt", json!({"text":text}), Some(Action::Prompt))
            }
            Some(Command::Cancel) => ("agent.cancel", json!({}), Some(Action::Selection)),
            Some(Command::NewSession) => ("session.new", json!({}), Some(Action::Session)),
            Some(Command::ResumeSession(id)) => {
                ("session.resume", json!({"id":id}), Some(Action::Session))
            }
            Some(Command::CycleModel) => ("model.cycle", json!({}), Some(Action::Selection)),
            Some(Command::CycleThinking) => ("thinking.cycle", json!({}), Some(Action::Selection)),
            Some(Command::ListSessions) => ("session.list", json!({}), Some(Action::Catalog)),
            Some(Command::Exit) => break,
            None => ("agent.state", json!({}), None),
        };
        let result: Result<Option<Update>> = if action == Some(Action::Catalog) {
            core.client
                .call(method, params)
                .await
                .map(|sessions| Some(Update::Sessions(sessions)))
        } else {
            core.client
                .call::<AgentState>(method, params)
                .await
                .map(|state| {
                    let changed =
                        last_state.as_ref() != Some(&(state.session_id.clone(), state.revision));
                    last_state = Some((state.session_id.clone(), state.revision));
                    if let Some(action) = action {
                        Some(Update::Applied(action, state))
                    } else if changed || last_error.is_some() {
                        Some(Update::State(state))
                    } else {
                        None
                    }
                })
        };
        let update = match result {
            Ok(update) => {
                if last_error.take().is_some() {
                    log(Level::Info, "Core connection recovered", json!({}));
                }
                update
            }
            Err(error) => {
                let message = error.to_string();
                if action.is_some() || last_error.as_ref() != Some(&message) {
                    log(
                        Level::Warn,
                        "Core operation failed",
                        json!({"method":method,"error":message}),
                    );
                    last_error = Some(message.clone());
                    Some(Update::Error(action, message))
                } else {
                    None
                }
            }
        };
        if let Some(update) = update {
            tokio::select! { _ = updates.closed() => break, result = updates.send(update) => if result.is_err() { break; } }
        }
    }
    core.stop().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestDirectory;
    use std::path::Path;
    #[tokio::test]
    async fn stops_when_ui_disconnects_even_without_revision_changes_or_exit_command() {
        let home = TestDirectory::new();
        let mut core = CoreProcess::start_for_test(Path::new(env!("CARGO_MANIFEST_DIR")), &home.0)
            .await
            .unwrap();
        let initial = core.initialize(false).await.unwrap();
        let (_commands, command_rx) = mpsc::channel(8);
        let (updates, update_rx) = mpsc::channel(8);
        drop(update_rx);
        time::timeout(
            Duration::from_secs(5),
            run_worker(core, command_rx, updates, initial.revision),
        )
        .await
        .unwrap();
    }
}
