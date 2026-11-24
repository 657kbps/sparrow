//! Runtime context notices are injected into model requests at message
//! boundaries. They are not conversation messages: producers supply a stable
//! value plus rendered text, and an unchanged value creates no new notice.
//!
//! To add a source, add a variant here, render its body with `runtime_notice`,
//! return a `RuntimeContextUpdate::state` from a producer, and register the
//! producer in `SessionPermissions::runtime_context_updates` for session state,
//! or in `service::runtime_context` for one-shot updates.
use super::Session;
use serde::{Deserialize, Serialize};

/// Producers prefix every notice with this marker so transcripts can label
/// runtime state separately from user content.
pub(crate) const RUNTIME_CONTEXT_PREFIX: &str = "[runtime ";

/// Render a bounded advisory with the standard provenance guard. Producers
/// should keep `body` short and must not put user content in `source`.
pub(crate) fn runtime_notice(source: &str, body: impl std::fmt::Display) -> String {
    format!(
        "{RUNTIME_CONTEXT_PREFIX}{source} notice: this is runtime state, not a user request] {body}"
    )
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RuntimeContextSource {
    PermissionMode,
    Sandbox,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(crate) struct RuntimeContextNotice {
    pub(crate) at: usize,
    pub(crate) source: RuntimeContextSource,
    /// Stable producer state; a repeated value does not create a new notice.
    pub(crate) value: String,
    pub(crate) text: String,
}

#[derive(Clone, Debug)]
pub(crate) struct RuntimeContextUpdate {
    pub(crate) source: RuntimeContextSource,
    pub(crate) value: String,
    pub(crate) text: String,
}

impl RuntimeContextUpdate {
    pub(crate) fn state(
        source: RuntimeContextSource,
        value: impl Into<String>,
        text: impl Into<String>,
    ) -> Self {
        let text = text.into();
        debug_assert!(
            text.starts_with(RUNTIME_CONTEXT_PREFIX),
            "runtime context text must come from runtime_notice()"
        );
        Self {
            source,
            value: value.into(),
            text,
        }
    }
}

impl Session {
    /// The last value announced for this source in the projected history.
    pub(crate) fn last_runtime_context_value(&self, source: RuntimeContextSource) -> Option<&str> {
        self.runtime_context
            .iter()
            .rev()
            .find(|notice| notice.source == source && notice.at >= self.first_kept)
            .map(|notice| notice.value.as_str())
    }

    /// The last committed value strictly before boundary `before`.
    pub(crate) fn last_committed_runtime_context_value(
        &self,
        source: RuntimeContextSource,
        before: usize,
    ) -> Option<&str> {
        self.runtime_context
            .iter()
            .rev()
            .find(|notice| {
                notice.source == source && notice.at >= self.first_kept && notice.at < before
            })
            .map(|notice| notice.value.as_str())
    }

    /// Record a runtime notice until the projected history ends with this
    /// source's current value. Trailing changes at an unacted message boundary
    /// (`at == self.messages.len()`) replace one another—and cancel out when
    /// returning to the prior committed value once conversation history exists.
    pub(crate) fn sync_runtime_context(&mut self, update: RuntimeContextUpdate) -> Option<usize> {
        if self.last_runtime_context_value(update.source) == Some(update.value.as_str()) {
            return None;
        }
        let at = self.messages.len();
        let has_user = self.messages.iter().any(|message| message.role == "user");
        self.runtime_context
            .retain(|notice| !(notice.source == update.source && notice.at == at));
        if has_user
            && self.last_committed_runtime_context_value(update.source, at)
                == Some(update.value.as_str())
        {
            return None;
        }
        self.runtime_context.push(RuntimeContextNotice {
            at,
            source: update.source,
            value: update.value,
            text: update.text,
        });
        Some(self.runtime_context.len() - 1)
    }

    pub(crate) fn runtime_context_at(
        &self,
        at: usize,
    ) -> impl Iterator<Item = &RuntimeContextNotice> {
        self.runtime_context
            .iter()
            .filter(move |notice| notice.at == at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{
        config::{Config, Models},
        session::Message,
    };

    fn fixture() -> Session {
        let models: Models =
            serde_json::from_str(include_str!("../../../tests/fixtures/models.json")).unwrap();
        Session::new(
            std::path::Path::new("/tmp"),
            &models.default_selection(&Config::default()).unwrap(),
            "old".into(),
        )
    }

    fn state_update(value: &str, body: &str) -> RuntimeContextUpdate {
        RuntimeContextUpdate::state(
            RuntimeContextSource::PermissionMode,
            value,
            runtime_notice("permission", body),
        )
    }

    #[test]
    fn initial_values_replace_each_other_before_the_first_user_message() {
        let mut session = fixture();
        assert_eq!(
            session.sync_runtime_context(state_update("workspace_write", "first")),
            Some(0)
        );
        assert_eq!(
            session.sync_runtime_context(state_update("read_only", "second")),
            Some(0)
        );
        assert_eq!(session.runtime_context.len(), 1);
        assert_eq!(session.runtime_context[0].value, "read_only");
        assert_eq!(session.runtime_context[0].at, 0);
    }

    #[test]
    fn unchanged_values_do_not_create_notices_and_changes_append() {
        let mut session = fixture();
        session.messages.push(Message::user("hello".into()));
        assert!(
            session
                .sync_runtime_context(state_update("workspace_write", "first"))
                .is_some()
        );
        assert!(
            session
                .sync_runtime_context(state_update("workspace_write", "first"))
                .is_none()
        );
        session.messages.push(Message::assistant());
        assert_eq!(
            session.sync_runtime_context(state_update("read_only", "second")),
            Some(1)
        );
        assert_eq!(session.runtime_context.len(), 2);
        assert_eq!(session.runtime_context[1].at, 2);

        // Switching again at the same unacted boundary replaces the trailing notice,
        // and reverting back to the prior committed state removes the noise altogether.
        assert_eq!(
            session.sync_runtime_context(state_update("full_access", "third")),
            Some(1)
        );
        assert_eq!(session.runtime_context.len(), 2);
        assert_eq!(session.runtime_context[1].value, "full_access");
        assert!(
            session
                .sync_runtime_context(state_update("workspace_write", "revert"))
                .is_none()
        );
        assert_eq!(session.runtime_context.len(), 1);
    }
}
