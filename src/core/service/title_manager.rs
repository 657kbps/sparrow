//! Background title jobs are independent of the foreground generation token.
//! Commits still take the session lock to avoid saving stale session snapshots.
use super::{Active, Service};
use crate::core::{
    config::{self, Selection},
    mcp,
    session::Store,
    title,
};
use crate::logging::{Level, log};
use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::{collections::HashMap, sync::atomic::Ordering};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub(super) struct TitleManager {
    cancel: CancellationToken,
    jobs: Mutex<HashMap<String, tokio::task::JoinHandle<()>>>,
}

impl TitleManager {
    pub(super) fn cancel(&self) {
        self.cancel.cancel();
    }

    pub(super) async fn join(&self) -> Result<()> {
        let jobs: Vec<_> = self.jobs.lock().await.drain().map(|(_, job)| job).collect();
        for job in jobs {
            job.await.context("Title generation task failed")?;
        }
        Ok(())
    }
}

struct TitleJob {
    id: String,
    store: Store,
    selection: Selection,
    provider: config::Provider,
    user: String,
    timeouts: config::Timeouts,
}

impl Service {
    // Called with data locked: session saves, replacements and title commits share
    // that lock, so neither a stale snapshot nor another session can be overwritten.
    pub(super) async fn schedule_title(&self, active: &Active) {
        if self.shared.closing.load(Ordering::Relaxed) || active.session.title.is_some() {
            return;
        }
        let Some(user) = active.session.first_user_message() else {
            return;
        };
        let selection = match active.models.auxiliary_selection(&active.config) {
            Ok(Some(selection)) => selection,
            Ok(None) => return,
            Err(error) => {
                log(
                    Level::Warn,
                    "Cannot select title model",
                    json!({"error":error.to_string()}),
                );
                return;
            }
        };
        let mut jobs = self.shared.titles.jobs.lock().await;
        if jobs.contains_key(&active.session.id) || self.shared.closing.load(Ordering::Relaxed) {
            return;
        }
        let work = TitleJob {
            id: active.session.id.clone(),
            store: active.store.clone(),
            provider: active.models.providers[&selection.provider].clone(),
            selection,
            user: user.into(),
            timeouts: active.config.agent.timeouts(),
        };
        let service = self.clone();
        let id = work.id.clone();
        let handle = tokio::spawn(async move {
            use futures_util::FutureExt;
            let result = std::panic::AssertUnwindSafe(service.run_title(work))
                .catch_unwind()
                .await
                .unwrap_or_else(|_| Err(anyhow::anyhow!("Title generation task panicked")));
            if let Err(error) = result
                && !service.shared.titles.cancel.is_cancelled()
            {
                log(
                    Level::Warn,
                    "Session title generation failed",
                    json!({"sessionId":id,"error":crate::core::model::error_for_log(&error)}),
                );
            }
            service.shared.titles.jobs.lock().await.remove(&id);
        });
        jobs.insert(active.session.id.clone(), handle);
    }

    async fn run_title(&self, work: TitleJob) -> Result<()> {
        let title = title::generate(
            &self.shared.client,
            &work.provider,
            &work.selection,
            &work.user,
            work.timeouts,
            &self.shared.titles.cancel,
        )
        .await?;
        let receipt = {
            let mut data = self.shared.data.lock().await;
            ensure!(
                !self.shared.titles.cancel.is_cancelled(),
                "Title generation cancelled"
            );
            let active = data.as_mut().context("Agent unavailable")?;
            if active.session.id == work.id {
                if active.session.title.is_some() {
                    return Ok(());
                }
                active.session.title = Some(title.clone());
                Some(active.store.checkpoint(&active.session))
            } else {
                None
            }
        };
        match receipt {
            Some(receipt) => {
                if let Err(error) = receipt.wait().await {
                    let mut data = self.shared.data.lock().await;
                    if let Some(active) = data.as_mut()
                        && active.session.id == work.id
                        && active.session.title.as_deref() == Some(title.as_str())
                    {
                        active.session.title = None;
                    }
                    return Err(error);
                }
            }
            None => {
                work.store.set_title(&work.id, title).await?;
            }
        }
        self.changed();
        mcp::changed(&self.shared.catalog_changes);
        Ok(())
    }
}

#[cfg(test)]
mod title_test;
