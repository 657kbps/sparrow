//! Read-only diagnostics: decode locally, disclose only statistics or a bounded page.
use super::*;
use std::collections::BTreeMap;

pub(crate) fn inspect(
    path: &Path,
    offset: Option<usize>,
    limit: usize,
    pattern: Option<&str>,
) -> Result<Value> {
    ensure!((1..=50).contains(&limit), "Inspection limit must be 1..=50");
    let base_len = std::fs::metadata(path)?.len();
    let wal_len = std::fs::metadata(journal::sidecar(path, "wal"))
        .map(|meta| meta.len())
        .unwrap_or(0);
    ensure!(
        base_len.saturating_add(wal_len) <= 256 * 1024 * 1024,
        "Snapshot exceeds the 256 MiB inspection limit"
    );
    let filter = pattern
        .map(|pattern| {
            ensure!(pattern.len() <= 4096, "Inspection regex exceeds 4096 bytes");
            Ok(regex::RegexBuilder::new(pattern)
                .size_limit(1024 * 1024)
                .build()?)
        })
        .transpose()?;
    let session = read_snapshot(path)?;
    let mut roles = BTreeMap::<&str, usize>::new();
    let mut tools = BTreeMap::<&str, usize>::new();
    let mut input = 0u64;
    let mut cached = 0u64;
    let mut output = 0u64;
    let mut reported = 0;
    for message in &session.messages {
        *roles.entry(message.role.as_str()).or_default() += 1;
        for call in &message.calls {
            *tools.entry(call.name.as_str()).or_default() += 1;
        }
        if let Some(usage) = &message.usage {
            reported += 1;
            input = input.saturating_add(usage.input_tokens.unwrap_or(0));
            cached = cached.saturating_add(usage.cached_input_tokens.unwrap_or(0));
            output = output.saturating_add(usage.output_tokens.unwrap_or(0));
        }
    }
    let mut page = Vec::new();
    let mut next = None;
    if let Some(offset) = offset {
        for (index, message) in session.messages.iter().enumerate().skip(offset) {
            if filter.as_ref().is_some_and(|filter| {
                !filter.is_match(&message.text)
                    && !message
                        .calls
                        .iter()
                        .any(|call| filter.is_match(&call.name) || filter.is_match(&call.arguments))
            }) {
                continue;
            }
            if page.len() == limit {
                next = Some(index);
                break;
            }
            page.push(json!({"index":index,"role":message.role,"tool":message.tool_name,
                "error":message.is_error,"started_at":message.started_at,"finished_at":message.finished_at,
                "text":message.text.chars().take(512).collect::<String>(),"text_chars":message.text.chars().count(),
                "calls":message.calls.iter().take(16).map(|call| json!({"name":call.name,"argument_bytes":call.arguments.len()})).collect::<Vec<_>>(),
                "calls_truncated":message.calls.len() > 16}));
        }
    }
    Ok(
        json!({"id":session.id,"parent_session_id":session.parent_session_id,
        "messages":session.messages.len(),"roles":roles,"tool_calls":tools,"first_kept":session.first_kept,
        "usage":{"reported_messages":reported,"reported_input_tokens":input,"reported_cached_input_tokens":cached,"reported_output_tokens":output},
        "page":page,"next_offset":next,
        "notice":"Read-only statistics; absent usage is unknown, not zero cost. Cached tokens are included in input. Reasoning tokens are not added to output. No session restoration, MCP connection or model request was performed."}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn default_inspection_does_not_disclose_conversation_text() {
        let home = crate::core::test_support::configured_home();
        let cwd = home.path();
        let (config, models) = crate::core::config::load(cwd).await.unwrap();
        let selection = models.default_selection(&config).unwrap();
        let mut session = Session::new(cwd, &selection, String::new());
        session
            .messages
            .push(Message::user("PRIVATE_CONTENT".into()));
        let store = Store::new(cwd, cwd);
        store.save(&session).await.unwrap();
        let path = store.snapshot_path_for_test(&session.id);
        let summary = inspect(&path, None, 10, None).unwrap();
        assert_eq!(summary["roles"]["user"], 1);
        assert!(!summary.to_string().contains("PRIVATE_CONTENT"));
        let page = inspect(&path, Some(0), 1, Some("PRIVATE")).unwrap();
        assert_eq!(page["page"][0]["text"], "PRIVATE_CONTENT");
        assert!(inspect(&path, Some(0), 51, None).is_err());
    }
}
