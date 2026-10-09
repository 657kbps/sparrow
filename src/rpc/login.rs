//! Local authentication is independent of agent jobs and never sent through RPC.
use crate::core::auth::{self, LoginEvent, LoginMethod};
use std::path::Path;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub(super) struct Login {
    pub id: uuid::Uuid,
    task: Option<tokio::task::JoinHandle<()>>,
    cancel: CancellationToken,
    events: mpsc::Receiver<LoginEvent>,
}
impl Default for Login {
    fn default() -> Self {
        Self {
            id: uuid::Uuid::nil(),
            task: None,
            cancel: CancellationToken::new(),
            events: mpsc::channel(1).1,
        }
    }
}
impl Login {
    pub fn active(&self) -> bool {
        self.task.is_some()
    }
    pub fn start(&mut self, home: &Path, id: uuid::Uuid, method: LoginMethod) {
        self.stop();
        self.id = id;
        self.cancel = CancellationToken::new();
        let (events, received) = mpsc::channel(4);
        self.events = received;
        let home = home.to_path_buf();
        let cancel = self.cancel.clone();
        self.task = Some(tokio::spawn(async move {
            if let Err(error) = auth::login(&home, method, events.clone(), cancel).await {
                let message = crate::logging::error(&error);
                let _ = events.send(LoginEvent::Error(message)).await;
            }
        }));
    }
    pub async fn next(&mut self) -> Option<(uuid::Uuid, LoginEvent)> {
        let event = self.events.recv().await;
        if let Some(LoginEvent::DeviceCode { url, .. }) = &event {
            let url = url.clone();
            tokio::task::spawn_blocking(move || {
                let _ = open::that_detached(url);
            });
        }
        if matches!(
            event,
            None | Some(LoginEvent::Complete | LoginEvent::Error(_))
        ) {
            self.task.take();
        }
        event.map(|event| (self.id, event))
    }
    pub fn stop(&mut self) {
        self.cancel.cancel();
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}
impl Drop for Login {
    fn drop(&mut self) {
        self.stop();
    }
}
