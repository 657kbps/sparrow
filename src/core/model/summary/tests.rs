use super::*;

#[test]
fn split_batches_keep_every_entry_in_chronological_order() {
    let mut batch = vec![
        "first".into(),
        "second".into(),
        "third".into(),
        "fourth".into(),
    ];
    let mut pending = VecDeque::from(["fifth".into()]);
    assert!(split_batch(&mut batch, &mut pending));
    assert!(split_batch(&mut batch, &mut pending));
    assert!(!split_batch(&mut batch, &mut pending));
    assert_eq!(batch, ["first"]);
    assert_eq!(pending, ["second", "third", "fourth", "fifth"]);
}

#[test]
fn splitting_one_large_unicode_entry_preserves_all_text() {
    let original = "用户要求：保留🙂准确的路径与约束。".repeat(1000);
    let mut batch = vec![original.clone()];
    let mut pending = VecDeque::new();
    let mut fragments = Vec::new();
    loop {
        while split_batch(&mut batch, &mut pending) {}
        assert!(batch[0].len() <= MIN_FRAGMENT_BYTES);
        fragments.append(&mut batch);
        match pending.pop_front() {
            Some(next) => batch.push(next),
            None => break,
        }
    }
    let reconstructed = fragments
        .join("")
        .replace("[Continuation of previous transcript entry]\n", "");
    assert_eq!(reconstructed, original);
}

#[test]
fn tool_transcript_bounds_text_and_structured_data_together_and_marks_omissions() {
    let entry = transcript_entry(Input::ToolResult {
        id: "mcp-call".into(),
        text: "start".repeat(1000),
        structured: Some(json!({"result": "middle".repeat(10000), "tail": "JSON_END"})),
        images: vec![types::Image {
            url: "PRIVATE_IMAGE_DATA".into(),
            detail: "auto".into(),
        }],
        is_error: true,
    })
    .unwrap();
    assert!(entry.starts_with("[Tool result mcp-call; error=true; images=1]"));
    assert!(entry.contains("tokens truncated"));
    assert!(entry.contains("JSON_END"));
    assert!(!entry.contains("PRIVATE_IMAGE_DATA"));
    assert!(entry.len() < TOOL_RESULT_TOKENS as usize * 4 + 150);
}

#[tokio::test]
async fn summary_metadata_keeps_workspace_provenance_in_chronological_order() {
    let home = crate::core::test_support::configured_home();
    let (config, models) = crate::core::config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    let mut session = Session::new(home.path(), &selection, "FOREGROUND_INSTRUCTIONS".into());
    session.messages = vec![
        Message::user("inspect relative.txt".into()),
        Message {
            text: "OLD_OBSERVATION in relative.txt".into(),
            ..Message::assistant()
        },
    ]
    .into();
    // An instruction update at the same boundary must not suppress metadata.
    session.sync_instructions("UPDATED_FOREGROUND_INSTRUCTIONS".into());
    session
        .workspace_changes
        .push(crate::core::session::WorkspaceChange {
            at: 2,
            from: "/workspace/original".into(),
            to: "/workspace/worktree".into(),
            baseline: "baseline-abc123".into(),
        });
    session.cwd = "/workspace/worktree".into();
    session
        .messages
        .push(Message::user("inspect relative.txt again".into()));
    session.sync_workspace("/workspace/worktree".into(), Some("feature-new".into()));
    session.messages.push(Message {
        text: "NEW_OBSERVATION in relative.txt".into(),
        ..Message::assistant()
    });
    let request = compaction_request(&session, &selection, provider, 8192);
    let transcript = request
        .inputs
        .iter()
        .filter_map(|input| text(input).ok())
        .collect::<Vec<_>>()
        .join("\n");
    let initial = transcript.find("/workspace/original").unwrap();
    let old = transcript.find("OLD_OBSERVATION").unwrap();
    let transition = transcript.find("[Recorded workspace transition").unwrap();
    let baseline = transcript.find("baseline-abc123").unwrap();
    let new = transcript.find("NEW_OBSERVATION").unwrap();
    assert!(initial < old && old < transition && transition < baseline && baseline < new);
    assert!(transcript.contains("/workspace/original -> /workspace/worktree"));
    let snapshot = transcript.find("[Recorded workspace snapshot").unwrap();
    let branch = transcript.find("feature-new").unwrap();
    assert!(baseline < snapshot && snapshot < branch && branch < new);
    assert!(transcript.contains("not an instruction to switch directories"));
    assert!(!transcript.contains("FOREGROUND_INSTRUCTIONS"));
}

#[test]
fn transcript_excludes_historical_reasoning_and_private_state() {
    let entry = transcript_entry(Input::Assistant {
        text: "verified visible progress".into(),
        reasoning: "PRIVATE_REASONING".into(),
        calls: vec![],
        state: Some(ProviderState {
            format_version: 1,
            protocol: "openai-responses".into(),
            model: "test".into(),
            source: "origin".into(),
            items: vec![json!({"encrypted_content": "PRIVATE_CIPHERTEXT"})],
        }),
    })
    .unwrap();
    assert!(entry.contains("verified visible progress"));
    assert!(!entry.contains("PRIVATE_"));
    let entry = transcript_entry(Input::User(vec![
        Content::Text("inspect attached diagram".into()),
        Content::Image(types::Image {
            url: "PRIVATE_IMAGE_DATA".into(),
            detail: "auto".into(),
        }),
    ]))
    .unwrap();
    assert!(entry.contains("Image omitted"));
    assert!(!entry.contains("PRIVATE_IMAGE_DATA"));
}
