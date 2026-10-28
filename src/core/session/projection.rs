//! Per-message projection cache and versioned tail patches for the in-process UI.
use super::*;
use std::{collections::VecDeque, sync::Mutex};

const MAX_REVISION_HISTORY: usize = 16;
// Session IDs survive staging and disk reloads; revision identities must also
// distinguish independent projections of the same saved session.
static NEXT_REVISION: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[derive(Default, Debug)]
pub struct Projection {
    cache: Mutex<Cache>,
}

impl Clone for Projection {
    fn clone(&self) -> Self {
        // Staged sessions can replace the live session without changing its ID.
        // Globally unique revisions force an accurate refresh on replacement
        // without copying historical projection data into every disk checkpoint.
        Self::default()
    }
}

#[derive(Default, Debug)]
struct Cache {
    initialized: bool,
    context_digest: [u8; 32],
    messages: Vec<Chunk>,
    notices_digest: [u8; 32],
    notice_items: Vec<(usize, Arc<ConversationItem>)>,
    items: Vec<Arc<ConversationItem>>,
    revision: u64,
    /// `(source_revision, min_common_prefix_to_current)` for multi-step delta patches.
    history: VecDeque<(u64, usize)>,
}

#[derive(Debug)]
struct Chunk {
    sources: Vec<history::Cell<Message>>,
    items: Vec<Arc<ConversationItem>>,
}

struct HashWriter(Sha256);

impl Write for HashWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn digest_json(write: impl FnOnce(&mut HashWriter) -> serde_json::Result<()>) -> [u8; 32] {
    let mut writer = HashWriter(Sha256::new());
    write(&mut writer).expect("Serializable projection state");
    writer.0.finalize().into()
}

impl Session {
    pub(crate) fn projected(
        &self,
        transient: &[(usize, ConversationItem)],
        since: Option<u64>,
    ) -> (u64, Option<usize>, Vec<ConversationItem>) {
        let mut cache = self
            .projection
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let context_digest = digest_json(|writer| {
            serde_json::to_writer(&mut *writer, &self.initial_tools)?;
            for change in &self.context_changes {
                if !change.added.is_empty() || !change.removed.is_empty() {
                    serde_json::to_writer(
                        &mut *writer,
                        &(change.at, &change.added, &change.removed),
                    )?;
                }
            }
            Ok(())
        });
        if !cache.initialized || context_digest != cache.context_digest {
            cache.messages.clear();
            cache.context_digest = context_digest;
        }
        cache.messages.truncate(self.messages.len());
        let cells = self.messages.cells();
        for index in 0..cells.len() {
            let end = if cells[index].role == "assistant" {
                index
                    + 1
                    + cells[index + 1..]
                        .iter()
                        .take_while(|m| m.role == "tool")
                        .count()
            } else {
                index + 1
            };
            let sources = &cells[index..end];
            let same = cache.messages.get(index).is_some_and(|old| {
                old.sources.len() == sources.len()
                    && old.sources.iter().zip(sources).all(|(a, b)| a.same(b))
            });
            if !same {
                let chunk = Chunk {
                    sources: sources.to_vec(),
                    items: self
                        .render_range(index, index + 1)
                        .into_iter()
                        .map(Arc::new)
                        .collect(),
                };
                if index == cache.messages.len() {
                    cache.messages.push(chunk);
                } else {
                    cache.messages[index] = chunk;
                }
            }
        }
        let notices_digest =
            digest_json(|writer| serde_json::to_writer(writer, &(&self.notices, transient)));
        if !cache.initialized || notices_digest != cache.notices_digest {
            cache.notice_items = self
                .notices
                .iter()
                .chain(transient)
                .filter(|(at, _)| *at <= self.messages.len())
                .map(|(at, item)| (*at, Arc::new(item.clone())))
                .collect();
            cache.notice_items.sort_by_key(|(at, _)| *at);
            cache.notices_digest = notices_digest;
        }
        let mut next = Vec::with_capacity(cache.items.len().max(self.messages.len()));
        let mut notices = cache.notice_items.iter().peekable();
        for index in 0..=self.messages.len() {
            while notices.peek().is_some_and(|(at, _)| *at == index) {
                next.push(notices.next().unwrap().1.clone());
            }
            if let Some(chunk) = cache.messages.get(index) {
                next.extend(chunk.items.iter().cloned());
            }
        }
        if !cache.initialized {
            cache.initialized = true;
            cache.revision =
                NEXT_REVISION.fetch_add(1, std::sync::atomic::Ordering::Relaxed) as u64 + 1;
            cache.items = next;
        } else {
            let from = cache
                .items
                .iter()
                .zip(&next)
                .take_while(|(a, b)| Arc::ptr_eq(a, b))
                .count();
            if from != cache.items.len() || from != next.len() {
                for (_, min_from) in &mut cache.history {
                    *min_from = (*min_from).min(from);
                }
                if cache.history.len() == MAX_REVISION_HISTORY {
                    cache.history.pop_front();
                }
                let revision = cache.revision;
                cache.history.push_back((revision, from));
                cache.revision =
                    NEXT_REVISION.fetch_add(1, std::sync::atomic::Ordering::Relaxed) as u64 + 1;
                cache.items = next;
            }
        }
        let patch = match since {
            Some(revision) if revision == cache.revision => Some(cache.items.len()),
            Some(revision) => cache
                .history
                .iter()
                .find_map(|(old_rev, min_from)| (*old_rev == revision).then_some(*min_from)),
            None => None,
        };
        let items = cache.items[patch.unwrap_or(0)..]
            .iter()
            .map(|item| (**item).clone())
            .collect();
        (cache.revision, patch, items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply_patch(
        current: &mut Vec<ConversationItem>,
        patch: Option<usize>,
        mut delta: Vec<ConversationItem>,
    ) {
        match patch {
            Some(from) => {
                assert!(
                    from <= current.len(),
                    "patch offset {from} > {}",
                    current.len()
                );
                current.truncate(from);
                current.append(&mut delta);
            }
            None => *current = delta,
        }
    }

    #[tokio::test]
    async fn staged_session_replacement_preserves_existing_ui_cursors() {
        let home = crate::core::test_support::configured_home();
        let (config, models) = crate::core::config::load(home.path()).await.unwrap();
        let selection = models.default_selection(&config).unwrap();
        let mut session = Session::new(home.path(), &selection, String::new());
        session.messages.push(Message::user("original".into()));
        let (revision, _, mut mirrored) = session.projected(&[], None);

        // Compaction stages a cloned session and installs it under the same ID.
        let mut staged = session.clone();
        staged.messages.push(Message::user("staged update".into()));
        let (staged_revision, _, _) = staged.projected(&[], None);
        assert!(staged_revision > revision);
        let (original_revision, patch, delta) = session.projected(&[], Some(revision));
        assert_eq!(original_revision, revision);
        assert_eq!(patch, Some(mirrored.len()));
        assert!(delta.is_empty(), "staged projection mutated the live cache");

        session = staged;
        let (next_revision, patch, delta) = session.projected(&[], Some(revision));
        assert!(next_revision > revision);
        apply_patch(&mut mirrored, patch, delta);
        assert_eq!(mirrored.len(), 2);
        assert_eq!(mirrored[1].text, "staged update");

        // Resuming the same session from disk creates a fresh projection too.
        let reloaded =
            serde_json::from_value::<Session>(serde_json::to_value(&session).unwrap()).unwrap();
        let (reloaded_revision, patch, items) = reloaded.projected(&[], Some(next_revision));
        assert!(reloaded_revision > next_revision);
        assert_eq!(patch, None);
        assert_eq!(items, mirrored);
    }

    #[tokio::test]
    async fn incremental_projection_handles_streaming_skipped_revisions_tool_results_notices_clones_and_rewind()
     {
        let home = crate::core::test_support::configured_home();
        let (config, models) = crate::core::config::load(home.path()).await.unwrap();
        let selection = models.default_selection(&config).unwrap();
        let mut session = Session::new(home.path(), &selection, "system".into());
        session
            .messages
            .push(Message::user("first question".into()));
        session.messages.push(Message {
            role: "assistant".into(),
            text: "first answer".into(),
            finished_at: Some(1_000),
            ..Message::default()
        });

        let (rev1, patch1, items1) = session.projected(&[], None);
        assert_eq!(patch1, None);
        let mut mirrored = Vec::new();
        apply_patch(&mut mirrored, patch1, items1);
        assert_eq!(mirrored, session.items());

        // Multi-step streaming on a new turn; verify both step-by-step and coalesced (skipped-rev) patches.
        session
            .messages
            .push(Message::user("second question".into()));
        let (rev2, patch2, delta2) = session.projected(&[], Some(rev1));
        assert_eq!(patch2, Some(2));
        let mut coalesced = mirrored.clone();
        apply_patch(&mut mirrored, patch2, delta2);
        assert_eq!(mirrored, session.items());

        session.messages.push(Message {
            role: "assistant".into(),
            text: "part 1".into(),
            started_at: 2_000,
            ..Message::default()
        });
        let (rev3, patch3, delta3) = session.projected(&[], Some(rev2));
        assert_eq!(patch3, Some(3));
        apply_patch(&mut mirrored, patch3, delta3);
        assert_eq!(mirrored, session.items());

        session.messages[3].text.push_str(" + part 2");
        let (rev4, patch4, delta4) = session.projected(&[], Some(rev3));
        assert_eq!(patch4, Some(3));
        apply_patch(&mut mirrored, patch4, delta4);
        assert_eq!(mirrored, session.items());

        // UI poll that coalesced rev2..rev4 still receives an exact tail delta from rev1!
        let (rev4_again, skipped_patch, skipped_delta) = session.projected(&[], Some(rev1));
        assert_eq!(rev4_again, rev4);
        assert_eq!(skipped_patch, Some(2));
        apply_patch(&mut coalesced, skipped_patch, skipped_delta);
        assert_eq!(coalesced, session.items());

        // Cloning the session for background checkpointing must NOT pollute live revisions.
        let mut cloned = session.clone();
        cloned.messages.push(Message::user("detached clone".into()));
        let _ = cloned.projected(&[], None);
        let (same_rev, noop_patch, noop_delta) = session.projected(&[], Some(rev4));
        assert_eq!(same_rev, rev4);
        assert_eq!(noop_patch, Some(mirrored.len()));
        assert!(noop_delta.is_empty());

        // Tool call on assistant followed by tool result updates the assistant's rendered tool item.
        session.messages[3].finished_at = Some(2_100);
        session.messages[3].calls.push(ToolCall {
            id: "call-1".into(),
            name: "exec".into(),
            arguments: r#"{"program":"cargo","args":["check"]}"#.into(),
        });
        let (rev5, patch5, delta5) = session.projected(&[], Some(rev4));
        assert!(patch5.is_some());
        apply_patch(&mut mirrored, patch5, delta5);
        assert_eq!(mirrored, session.items());

        session.messages.push(Message {
            role: "tool".into(),
            tool_call_id: "call-1".into(),
            tool_name: "exec".into(),
            text: "Finished `dev` profile".into(),
            started_at: 2_100,
            finished_at: Some(2_200),
            ..Message::default()
        });
        let (rev6, patch6, delta6) = session.projected(&[], Some(rev5));
        assert!(patch6.is_some());
        apply_patch(&mut mirrored, patch6, delta6);
        assert_eq!(mirrored, session.items());

        // Transient retry notice appears and disappears as a tail patch.
        let mut retry = item(ItemKind::ToolCall, "Retrying request".into());
        retry.tool_name = Some("retry".into());
        retry.status = Some("running".into());
        let transient = [(session.messages.len(), retry)];
        let (rev7, patch7, delta7) = session.projected(&transient, Some(rev6));
        assert_eq!(patch7, Some(session.items().len()));
        apply_patch(&mut mirrored, patch7, delta7);
        let mut expected_with_transient = session.items();
        expected_with_transient.push(transient[0].1.clone());
        assert_eq!(mirrored, expected_with_transient);

        let (rev8, patch8, delta8) = session.projected(&[], Some(rev7));
        assert_eq!(patch8, Some(session.items().len()));
        assert!(delta8.is_empty());
        apply_patch(&mut mirrored, patch8, delta8);
        assert_eq!(mirrored, session.items());

        // Rewinding truncates cleanly via patch offset.
        session.rewind_to(2);
        let (rev9, patch9, delta9) = session.projected(&[], Some(rev8));
        assert_eq!(patch9, Some(2));
        assert!(delta9.is_empty());
        apply_patch(&mut mirrored, patch9, delta9);
        assert_eq!(mirrored, session.items());

        // Advancing past MAX_REVISION_HISTORY (16) falls back cleanly to a full snapshot (`None`).
        for i in 0..20 {
            session.messages.push(Message::user(format!("extra-{i}")));
            let _ = session.projected(&[], None);
        }
        let (_, expired_patch, full_items) = session.projected(&[], Some(rev9));
        assert_eq!(expired_patch, None);
        assert_eq!(full_items, session.items());
    }
}
