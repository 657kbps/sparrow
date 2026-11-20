use super::*;
use crate::core::{
    compaction,
    config::{Config, Models},
    model,
};
use rig_core::message::{Origin, Reasoning, StopReason, ToolFunction, ToolName};
use serde_json::json;
use std::path::Path;

fn fixture() -> Session {
    let models: Models =
        serde_json::from_str(include_str!("../../../../tests/fixtures/models.json")).unwrap();
    Session::new(
        Path::new("/test"),
        &models.default_selection(&Config::default()).unwrap(),
        "rules".into(),
    )
}

fn native_message(text: &str) -> Message {
    let arguments = json!({"command":"unique-command-payload", "nested":{"z":1,"a":2}});
    let content = vec![
        AssistantContent::Reasoning(Reasoning::new("unique-reasoning-payload")).with_native(
            json!({
                "type":"reasoning", "id":"rs_1", "encrypted_content":"private-ciphertext",
                "summary":[{"type":"summary_text","text":"unique-reasoning-payload"}]
            }),
        ),
        AssistantContent::text(text).with_native(json!({
            "type":"message", "id":"msg_1", "status":"completed", "role":"assistant",
            "content":[{"type":"output_text","text":text,"annotations":[]}]
        })),
        AssistantContent::ToolCall(rig_core::message::ToolCall::from_wire(
            "call_1",
            ToolFunction::parse(ToolName::new("bash").unwrap(), &arguments.to_string()),
        ))
        .with_native(json!({
            "type":"function_call", "id":"fc_1", "call_id":"call_1", "name":"bash",
            "arguments":arguments.to_string(), "status":"completed"
        })),
    ];
    let head = AssistantMessage::new(content)
        .with_origin(Origin::new("openai.responses", "openai", "model"))
        .with_stop(StopReason::ToolUse);
    let (text, reasoning, calls) = assistant_view(&head).unwrap();
    Message {
        text,
        reasoning,
        calls,
        finished_at: Some(100),
        provider_state: Some(ProviderState {
            format_version: 1,
            protocol: "openai-responses".into(),
            model: "model".into(),
            source: "account".into(),
            items: vec![serde_json::to_value(head).unwrap()],
        }),
        ..Message::assistant()
    }
}

fn round_trip(session: &Session) -> (String, Session) {
    let json = serde_json::to_string(&StoredSession::encode(session.clone()).unwrap()).unwrap();
    let restored = serde_json::from_str::<StoredSession>(&json)
        .unwrap()
        .decode()
        .unwrap();
    assert_eq!(
        serde_json::to_value(&restored).unwrap(),
        serde_json::to_value(session).unwrap()
    );
    (json, restored)
}

#[test]
fn legacy_collaboration_fields_are_ignored_by_disk_codec() {
    let mut session = fixture();
    session
        .messages
        .push(Message::user("ordinary history".into()));
    let mut stored = serde_json::to_value(StoredSession::encode(session.clone()).unwrap()).unwrap();
    stored["record"]["parent_session_id"] = json!("legacy-parent");
    stored["record"]["collaboration_task"] = json!({"task_id":"legacy-task"});
    stored["record"]["subagent_turn"] = json!(3);
    stored["record"]["subagent_turn_start"] = json!(0);
    stored["record"]["context_changes"] =
        json!([{"at":1,"collaboration":{"cursor":1,"brief_revision":2,"payload":"legacy board"}}]);
    let restored = serde_json::from_value::<StoredSession>(stored)
        .unwrap()
        .decode()
        .unwrap();
    assert_eq!(restored.messages[0].text, session.messages[0].text);
    assert_eq!(restored.context_changes.len(), 1);
    let encoded = serde_json::to_value(StoredSession::encode(restored).unwrap()).unwrap();
    assert!(encoded["record"].get("parent_session_id").is_none());
    assert!(
        encoded["record"]["context_changes"][0]
            .get("collaboration")
            .is_none()
    );
}

#[test]
fn native_and_canonical_payloads_are_stored_once_and_round_trip_losslessly() {
    let mut session = fixture();
    let text = "unique-answer-payload".repeat(5000);
    session.messages.push(native_message(&text));
    let raw_size = serde_json::to_string(&session).unwrap().len();
    let (json, restored) = round_trip(&session);
    assert_eq!(json.matches("unique-answer-payload").count(), 5000);
    assert_eq!(json.matches("unique-reasoning-payload").count(), 1);
    assert_eq!(json.matches("unique-command-payload").count(), 1);
    assert!(
        json.len() < raw_size / 2,
        "{} >= {} / 2",
        json.len(),
        raw_size
    );
    assert!(!json.contains("provider_state"));
    assert!(!json.contains("\"view\""));
    let original: AssistantMessage = serde_json::from_value(
        session.messages[0].provider_state.as_ref().unwrap().items[0].clone(),
    )
    .unwrap();
    let decoded: AssistantMessage = serde_json::from_value(
        restored.messages[0].provider_state.as_ref().unwrap().items[0].clone(),
    )
    .unwrap();
    assert_eq!(decoded, original);
    assert!(
        decoded
            .content
            .iter()
            .all(|part| part.native_item().is_some())
    );
}

#[test]
fn numeric_json_answers_are_not_expanded_or_copied_into_native_items() {
    let mut session = fixture();
    let numbers = json!((0..10000).collect::<Vec<_>>());
    let text = numbers.to_string();
    session.messages.push(native_message(&text));
    session.messages.push(Message {
        role: "tool".into(),
        structured: Some(numbers),
        tool_call_id: "call_1".into(),
        tool_name: "bash".into(),
        ..Message::default()
    });
    let (json, _) = round_trip(&session);
    let stored: StoredSession = serde_json::from_str(&json).unwrap();
    assert_eq!(
        stored
            .payloads
            .iter()
            .filter(|value| *value == &text)
            .count(),
        1
    );
    if let Body::Tool {
        structured: Some(EncodedValue::Literal(value)),
        ..
    } = &stored.record.messages[1].body
    {
        assert!(value.is_array());
    } else {
        panic!("numeric results should stay compact")
    }
}

fn nested_objects(mut value: Value, depth: usize) -> Value {
    for _ in 0..depth {
        value = json!({"nested": value});
    }
    value
}

#[test]
fn deeply_nested_structured_results_and_native_json_strings_round_trip() {
    for depth in [
        MAX_INLINE_DEPTH - 1,
        MAX_INLINE_DEPTH,
        MAX_INLINE_DEPTH + 1,
        45,
        100,
        120,
    ] {
        for leaf in [json!("leaf"), json!(1)] {
            let mut session = fixture();
            let structured = nested_objects(leaf, depth);
            // These inputs are valid within the ordinary JSON parser's limit.
            let text = structured.to_string();
            assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), structured);
            session.messages.push(native_message(&text));
            session.messages.push(Message {
                role: "tool".into(),
                tool_call_id: "call_1".into(),
                tool_name: "mcp".into(),
                structured: Some(structured),
                ..Message::default()
            });
            let (json, _) = round_trip(&session);
            let stored: StoredSession = serde_json::from_str(&json).unwrap();
            if depth > MAX_INLINE_DEPTH {
                assert_eq!(
                    stored
                        .payloads
                        .iter()
                        .filter(|payload| *payload == &text)
                        .count(),
                    1,
                    "Deep canonical, native and structured JSON should share one payload"
                );
            }
        }
    }
}

#[test]
fn deeply_nested_arrays_round_trip_without_expanding_disk_nesting() {
    for leaf in [json!("leaf"), json!(1)] {
        let mut value = leaf;
        for _ in 0..120 {
            value = json!([value]);
        }
        let mut encoder = Encoder::default();
        let encoded = encoder.value(&value);
        assert!(matches!(encoded, EncodedValue::Json(_)));
        let encoded =
            serde_json::from_str::<EncodedValue>(&serde_json::to_string(&encoded).unwrap())
                .unwrap();
        assert_eq!(encoded.decode(&encoder.payloads).unwrap(), value);
    }
}

#[test]
fn deeply_nested_native_heads_round_trip_without_losing_extensions() {
    let head = AssistantMessage::new(vec![AssistantContent::text("answer").with_native(
        json!({"type":"message", "metadata":nested_objects(json!("deep-native-payload"), 100)}),
    )]);
    let mut message = native_message("answer");
    message.reasoning.clear();
    message.calls.clear();
    message.provider_state.as_mut().unwrap().items = vec![serde_json::to_value(head).unwrap()];
    let mut session = fixture();
    session.messages.push(message);
    let (json, _) = round_trip(&session);
    let stored: StoredSession = serde_json::from_str(&json).unwrap();
    assert!(matches!(
        stored.record.messages[0].body,
        Body::Assistant {
            content: AssistantBody::Native {
                head: EncodedValue::Json(_),
                ..
            },
            ..
        }
    ));
    assert_eq!(json.matches("deep-native-payload").count(), 1);
}

#[tokio::test]
async fn deeply_nested_results_survive_store_save_load_and_title_updates() {
    let home = tempfile::tempdir().unwrap();
    let mut session = fixture();
    session.messages.push(Message::user("task".into()));
    session.messages.push(Message {
        calls: vec![ToolCall {
            id: "call_1".into(),
            name: "mcp".into(),
            arguments: "{}".into(),
        }],
        finished_at: Some(100),
        ..Message::assistant()
    });
    session.messages.push(Message {
        role: "tool".into(),
        tool_call_id: "call_1".into(),
        tool_name: "mcp".into(),
        structured: Some(nested_objects(json!("leaf"), 100)),
        finished_at: Some(100),
        ..Message::default()
    });
    session.ensure_message_ids();
    let store = crate::core::session::Store::new(home.path(), Path::new(&session.cwd));
    store.save(&session).await.unwrap();
    let restored = store.load(Some(&session.id)).await.unwrap().unwrap();
    assert_eq!(
        serde_json::to_value(&restored).unwrap(),
        serde_json::to_value(&session).unwrap()
    );
    store
        .set_title(&session.id, "updated title".into())
        .await
        .unwrap();
    session.title = Some("updated title".into());
    let restored = store.load(Some(&session.id)).await.unwrap().unwrap();
    assert_eq!(
        serde_json::to_value(&restored).unwrap(),
        serde_json::to_value(&session).unwrap()
    );
}

#[test]
fn partial_streams_and_non_native_messages_keep_their_exact_view() {
    let mut session = fixture();
    let mut partial = native_message("final provider text");
    partial.text = "provisional partial text".into();
    partial.reasoning.clear();
    partial.calls.clear();
    partial.finished_at = None;
    session.messages.push(partial);
    session.messages.push(Message {
        text: "streamed without final state".into(),
        reasoning: "provisional reasoning".into(),
        calls: vec![ToolCall {
            id: String::new(),
            name: String::new(),
            arguments: "{incomplete".into(),
        }],
        ..Message::assistant()
    });
    let (json, _) = round_trip(&session);
    assert!(json.contains("\"view\""));
}

#[test]
fn file_tool_ranges_round_trip_without_changing_result_text() {
    let mut session = fixture();
    session.messages.push(Message {
        calls: vec![ToolCall {
            id: "edit_1".into(),
            name: "edit".into(),
            arguments: json!({"path":"file", "edits":[{"oldText":"old", "newText":"new"}]})
                .to_string(),
        }],
        ..Message::assistant()
    });
    session.messages.push(Message {
        role: "tool".into(),
        tool_call_id: "edit_1".into(),
        tool_name: "edit".into(),
        text: "Successfully replaced 1 block(s) in file".into(),
        tool_line_ranges: vec![(10, 20)],
        finished_at: Some(3),
        ..Message::default()
    });
    let (json, restored) = round_trip(&session);
    assert!(json.contains("\"line_ranges\":[[10,20]]"));
    assert_eq!(restored.items(), session.items());
    assert_eq!(restored.items()[0].command.as_deref(), Some("file:L10-20"));
    assert_eq!(
        restored.messages[1].result_text(),
        "Successfully replaced 1 block(s) in file"
    );

    // Old snapshots have no range metadata and remain readable.
    let old = json.replace(",\"line_ranges\":[[10,20]]", "");
    let restored = serde_json::from_str::<StoredSession>(&old)
        .unwrap()
        .decode()
        .unwrap();
    assert!(restored.messages[1].tool_line_ranges.is_empty());
    assert_eq!(restored.items()[0].command.as_deref(), Some("file"));
}

#[test]
fn file_previews_round_trip_separately_from_model_results_and_support_old_snapshots() {
    use crate::protocol::FilePreview;
    for (name, args, preview) in [
        (
            "read",
            json!({"path":"file","offset":10}),
            FilePreview::Content {
                text: "\n  read  \n".into(),
                start_line: 10,
            },
        ),
        (
            "write",
            json!({"path":"file","content":"\nwritten\n\n"}),
            FilePreview::Content {
                text: "\nwritten\n\n".into(),
                start_line: 1,
            },
        ),
        (
            "edit",
            json!({"path":"file","edits":[{"oldText":"old","newText":"new"}]}),
            FilePreview::Diff {
                text: "--- a/file\n+++ b/file\n@@ -1 +1 @@\n-old\n+new\n".into(),
            },
        ),
    ] {
        let mut session = fixture();
        session.messages.push(Message {
            calls: vec![ToolCall {
                id: "file_call".into(),
                name: name.into(),
                arguments: args.to_string(),
            }],
            ..Message::assistant()
        });
        session.messages.push(Message {
            role: "tool".into(),
            tool_call_id: "file_call".into(),
            tool_name: name.into(),
            text: "model-facing result".into(),
            tool_file_preview: Some(preview.clone()),
            finished_at: Some(3),
            ..Message::default()
        });
        let (_, restored) = round_trip(&session);
        assert_eq!(restored.items()[0].file_preview, Some(preview));
        assert_eq!(restored.messages[1].result_text(), "model-facing result");

        // A pre-preview snapshot remains readable. Writes can use their stored input;
        // edits must never invent a diff without the original snapshot.
        session.messages[1].tool_file_preview = None;
        let (json, restored) = round_trip(&session);
        assert!(!json.contains("file_preview"));
        if name == "write" {
            assert_eq!(
                restored.items()[0].file_preview,
                Some(FilePreview::Content {
                    text: "\nwritten\n\n".into(),
                    start_line: 1
                })
            );
        } else {
            assert!(restored.items()[0].file_preview.is_none());
        }
        session.messages[1].is_error = true;
        assert!(session.items()[0].file_preview.is_none());
    }
}

#[test]
fn user_display_images_and_typed_tool_results_share_exact_payloads() {
    let mut session = fixture();
    let image = json!({"type":"image_url","image_url":{"url":"data:image/png;base64,unique-image","detail":"auto"}});
    session.messages.push(Message {
        display_text: Some("display differs from expanded input".into()),
        images: vec![image.clone()],
        ..Message::user("expanded input".into())
    });
    session.messages.push(Message {
        role: "tool".into(),
        tool_call_id: "call_1".into(),
        tool_name: "mcp".into(),
        text: "literal tool output".into(),
        structured: Some(json!({"text":"literal tool output", "ref":3})),
        images: vec![image],
        is_error: true,
        finished_at: Some(3),
        ..Message::default()
    });
    let (json, _) = round_trip(&session);
    assert_eq!(json.matches("literal tool output").count(), 1);
    assert_eq!(
        json.matches("data:image/png;base64,unique-image").count(),
        1
    );
}

#[test]
fn encoded_json_is_unambiguous_and_preserves_json_string_order_and_whitespace() {
    let mut encoder = Encoder::default();
    for original in [
        json!({"ref":0,"literal":{"object":[]},"array":[null,true,12,"text"]}),
        Value::String("{\"z\":1,\"a\":\"shared-string\"}".into()),
        Value::String("{ \"z\":1, \"a\":\"shared-string\" }".into()),
        Value::String("not json {\"ref\":0}".into()),
    ] {
        let encoded = encoder.value(&original);
        let encoded =
            serde_json::from_str::<EncodedValue>(&serde_json::to_string(&encoded).unwrap())
                .unwrap();
        assert_eq!(encoded.decode(&encoder.payloads).unwrap(), original);
    }
    assert!(
        EncodedValue::Ref(Payload(usize::MAX))
            .decode(&encoder.payloads)
            .is_err()
    );
    assert!(
        EncodedValue::Json(Payload(usize::MAX))
            .decode(&encoder.payloads)
            .is_err()
    );
    let invalid_json = encoder.text("not JSON");
    assert!(
        EncodedValue::Json(invalid_json)
            .decode(&encoder.payloads)
            .unwrap_err()
            .to_string()
            .contains("Invalid JSON session payload")
    );
    let too_deep = encoder.text(&nested_objects(json!(1), 128).to_string());
    assert!(
        EncodedValue::Json(too_deep)
            .decode(&encoder.payloads)
            .is_err(),
        "JSON payload references must retain the parser's recursion safety limit"
    );
    assert!(
        EncodedValue::Literal(json!({"ref":"unencoded-text"}))
            .decode(&encoder.payloads)
            .is_err()
    );
    assert!(
        EncodedValue::Object(vec![
            ("duplicate".into(), EncodedValue::Literal(json!(1))),
            ("duplicate".into(), EncodedValue::Literal(json!(2))),
        ])
        .decode(&encoder.payloads)
        .is_err()
    );
}

fn checkpoint(session: &Session, generation: u64, replacement: Vec<Message>) -> ContextCheckpoint {
    ContextCheckpoint {
        format_version: 1,
        id: format!("checkpoint-{generation}"),
        generation,
        covers_through_message_id: session.messages.last().unwrap().id.clone(),
        replacement,
        estimated_context_tokens: 10,
    }
}

#[test]
fn checkpoints_reference_history_and_keep_truncation_views_and_rewind_versions() {
    let mut session = fixture();
    let original = "unique-retained-user-payload".repeat(100);
    let mut user = Message::user(original.clone());
    user.images = vec![json!({"image_url":{"url":"data:image/png;base64,retained-image"}})];
    session.messages.push(user);
    for generation in 1..=2 {
        session.checkpoints.push(checkpoint(
            &session,
            generation,
            vec![Message::user(format!(
                "{}summary-{generation}{}",
                compaction::SUMMARY_PREFIX,
                compaction::SUMMARY_SUFFIX
            ))],
        ));
    }
    // A replacement can carry an older truncated user view; it is stored as a
    // distinct payload instead of a duplicate of the full original message.
    let truncated = original.chars().take(200).collect::<String>();
    session.checkpoints.push(checkpoint(
        &session,
        3,
        vec![
            Message::user(truncated.clone()),
            Message::user(format!(
                "{}truncated-summary{}",
                compaction::SUMMARY_PREFIX,
                compaction::SUMMARY_SUFFIX
            )),
        ],
    ));
    for checkpoint in &session.checkpoints {
        checkpoint.validate(&session).unwrap();
    }
    let (json, mut restored) = round_trip(&session);
    let stored: StoredSession = serde_json::from_str(&json).unwrap();
    assert_eq!(
        stored
            .payloads
            .iter()
            .filter(|text| text.as_str() == original)
            .count(),
        1
    );
    assert_eq!(
        json.matches("data:image/png;base64,retained-image").count(),
        1
    );
    for checkpoint in &restored.checkpoints {
        checkpoint.validate(&restored).unwrap();
    }
    restored.rewind_to(0);
    let json = serde_json::to_string(&StoredSession::encode(restored).unwrap()).unwrap();
    assert!(!json.contains("unique-retained-user-payload"));
    assert!(!json.contains("retained-image"));
    assert!(!json.contains("truncated-summary"));
}

#[test]
fn missing_or_future_checkpoint_references_are_rejected() {
    let mut session = fixture();
    session.messages.push(Message::user("first".into()));
    let retained = vec![session.messages[0].clone(), Message::user("summary".into())];
    session.checkpoints.push(checkpoint(&session, 1, retained));
    session.messages.push(Message::user("future".into()));
    let mut future = StoredSession::encode(session.clone()).unwrap();
    if let ContextEntry::UserRef {
        message_id,
        metadata,
        ..
    } = &mut future.record.checkpoints[0].replacement[0]
    {
        *message_id = session.messages[1].id.clone();
        metadata.id.clone_from(message_id);
    }
    assert!(
        future
            .decode()
            .unwrap_err()
            .to_string()
            .contains("Missing checkpoint")
    );
    let mut stored = StoredSession::encode(session).unwrap();
    if let ContextEntry::UserRef { message_id, .. } =
        &mut stored.record.checkpoints[0].replacement[0]
    {
        *message_id = "missing".into();
    } else {
        panic!("expected reference")
    }
    assert!(
        stored
            .decode()
            .unwrap_err()
            .to_string()
            .contains("Missing checkpoint")
    );
}

#[test]
fn foreground_projection_is_identical_after_storage_round_trip() {
    let mut session = fixture();
    session.messages.push(Message::user("task".into()));
    let mut message = native_message("answer");
    message.calls.clear(); // Explicit view difference must also survive projection.
    session.messages.push(message);
    let (_, restored) = round_trip(&session);
    let models: Models =
        serde_json::from_str(include_str!("../../../../tests/fixtures/models.json")).unwrap();
    let selection = models.default_selection(&Config::default()).unwrap();
    let provider = &models.providers[&selection.provider];
    let before = model::request(&session, &selection, provider);
    let after = model::request(&restored, &selection, provider);
    assert_eq!(
        serde_json::to_value(&before.inputs).unwrap(),
        serde_json::to_value(&after.inputs).unwrap()
    );
    assert_eq!(before.max_output_tokens, after.max_output_tokens);
    assert_eq!(session.items(), restored.items());
}

#[test]
fn legacy_compaction_metadata_is_ignored_by_disk_codec() {
    let mut session = fixture();
    session.messages.push(Message::user("history".into()));
    session.checkpoints.push(checkpoint(
        &session,
        1,
        vec![Message::user("summary".into())],
    ));
    let mut stored = serde_json::to_value(StoredSession::encode(session.clone()).unwrap()).unwrap();
    stored["record"]["compactionDetails"] =
        json!({"readFiles":["old.txt"], "modifiedFiles":["old.txt"]});
    let checkpoint = &mut stored["record"]["checkpoints"][0];
    checkpoint["createdAt"] = json!(1);
    checkpoint["strategy"] = json!("local");
    checkpoint["source"] = json!({
        "provider":"old", "model":"old", "protocol":"openai-completions",
        "fingerprint":"old", "adapterVersion":"old"
    });
    checkpoint["referenceContextRevision"] = json!("old");
    checkpoint["referenceCommit"] = json!("old");
    let restored = serde_json::from_value::<StoredSession>(stored)
        .unwrap()
        .decode()
        .unwrap();
    assert_eq!(restored.messages.len(), session.messages.len());
    assert_eq!(restored.checkpoints.len(), 1);
    restored.checkpoints[0].validate(&restored).unwrap();
}
