use super::*;

fn function() -> Value {
    json!({"type":"function_call","call_id":"call_1","name":"bash","arguments":""})
}
#[test]
fn tool_input_cannot_change_after_arguments_done() {
    let mut decoder = Decoder::default();
    decoder
        .decode(json!({"type":"response.output_item.added","output_index":0,"item":function()}))
        .unwrap();
    decoder.decode(json!({"type":"response.function_call_arguments.done","output_index":0,"arguments":"{}"})).unwrap();
    assert!(decoder.decode(json!({"type":"response.function_call_arguments.delta","output_index":0,"delta":" "})).is_err());
    assert!(decoder.decode(json!({"type":"response.output_item.done","output_index":0,"item":{"type":"function_call","call_id":"call_1","name":"bash","arguments":"{} "}})).is_err());
}
#[test]
fn custom_tool_rejects_deltas_after_input_done_even_empty_ones() {
    let mut decoder = Decoder::new(DecoderOptions {
        grammar_properties: BTreeMap::from([("bash".into(), "command".into())]),
        ..Default::default()
    });
    decoder.decode(json!({"type":"response.output_item.added","output_index":0,"item":{"type":"custom_tool_call","call_id":"call_1","name":"bash","input":""}})).unwrap();
    decoder
        .decode(
            json!({"type":"response.custom_tool_call_input.done","output_index":0,"input":"echo"}),
        )
        .unwrap();
    assert!(
        decoder
            .decode(
                json!({"type":"response.custom_tool_call_input.delta","output_index":0,"delta":""})
            )
            .is_err()
    );
}
#[test]
fn deltas_must_belong_to_the_announced_item_kind() {
    for kind in [
        "response.reasoning_summary_text.delta",
        "response.output_text.delta",
        "response.custom_tool_call_input.delta",
    ] {
        let mut decoder = Decoder::default();
        decoder
            .decode(json!({"type":"response.output_item.added","output_index":0,"item":function()}))
            .unwrap();
        assert!(
            decoder
                .decode(json!({"type":kind,"output_index":0,"delta":"wrong kind"}))
                .is_err()
        );
    }
}
#[test]
fn completed_responses_require_inputs_and_cannot_omit_unfinished_items() {
    let mut item = function();
    item.as_object_mut().unwrap().shift_remove("arguments");
    assert!(
        Decoder::default()
            .response(json!({"status":"completed","output":[item]}))
            .is_err()
    );
    let mut decoder = Decoder::default();
    decoder
        .decode(json!({"type":"response.output_item.added","output_index":0,"item":function()}))
        .unwrap();
    assert!(
        decoder
            .response(json!({"status":"completed","output":[]}))
            .is_err()
    );
}
#[test]
fn empty_final_output_uses_finalized_stream_items_without_duplicating_text() {
    for kind in ["response.completed", "response.done"] {
        let mut decoder = Decoder::default();
        let mut message = crate::core::session::Message::assistant();
        let item = json!({"type":"message","id":"msg_1","role":"assistant",
            "status":"completed","phase":"final_answer",
            "content":[{"type":"output_text","text":"hello","annotations":[]}]});
        for event in [
            json!({"type":"response.output_item.added","output_index":0,
                "item":{"type":"message","id":"msg_1","role":"assistant","content":[]}}),
            json!({"type":"response.output_text.delta","output_index":0,"delta":"hel"}),
            json!({"type":"response.output_item.done","output_index":0,"item":item}),
            json!({"type":kind,"response":{"status":"completed","output":[],
                "usage":{"input_tokens":20,"output_tokens":7,"total_tokens":27}}}),
        ] {
            for event in decoder.decode(event).unwrap() {
                super::super::apply_event(&mut message, &event).unwrap();
            }
        }
        decoder.finish().unwrap();
        assert!(decoder.terminal());
        assert_eq!(message.text, "hello");
        assert_eq!(message.tokens, Some(27));
        assert_eq!(message.provider_state.unwrap().items, vec![item]);
    }
}
#[test]
fn empty_final_output_requires_every_stream_item_to_be_finalized() {
    for arguments_done in [false, true] {
        let mut decoder = Decoder::default();
        decoder
            .decode(json!({"type":"response.output_item.done","output_index":0,
            "item":{"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"signature"}}))
            .unwrap();
        decoder
            .decode(json!({"type":"response.output_item.added","output_index":1,"item":function()}))
            .unwrap();
        if arguments_done {
            decoder.decode(json!({"type":"response.function_call_arguments.done","output_index":1,"arguments":"{}"})).unwrap();
        }
        assert!(
            decoder
                .response(json!({"status":"completed","output":[]}))
                .is_err()
        );
        assert!(!decoder.terminal());
    }
}
#[test]
fn empty_final_output_cannot_hide_gaps_in_stream_indices() {
    let mut decoder = Decoder::default();
    decoder
        .decode(json!({"type":"response.output_item.done","output_index":1,"item":function()}))
        .unwrap();
    assert!(
        decoder
            .response(json!({"status":"completed","output":[]}))
            .is_err()
    );
}
#[test]
fn empty_final_output_preserves_custom_calls_and_encrypted_reasoning() {
    let mut decoder = Decoder::new(DecoderOptions {
        grammar_properties: BTreeMap::from([("bash".into(), "command".into())]),
        ..Default::default()
    });
    let mut message = crate::core::session::Message::assistant();
    let items = [
        json!({"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"signature"}),
        json!({"type":"custom_tool_call","id":"ctc_1","call_id":"call_1","name":"bash","input":"echo hello"}),
    ];
    for (index, item) in items.iter().enumerate() {
        for event in decoder
            .decode(json!({"type":"response.output_item.done","output_index":index,"item":item}))
            .unwrap()
        {
            super::super::apply_event(&mut message, &event).unwrap();
        }
    }
    let events = decoder
        .response(json!({"status":"completed","output":[]}))
        .unwrap();
    assert!(matches!(
        events.last(),
        Some(StreamEvent::Finish(FinishReason::ToolCalls))
    ));
    for event in events {
        super::super::apply_event(&mut message, &event).unwrap();
    }
    decoder.finish().unwrap();
    assert_eq!(message.calls.len(), 1);
    assert_eq!(message.calls[0].id, "call_1");
    assert_eq!(message.calls[0].name, "bash");
    assert_eq!(
        serde_json::from_str::<Value>(&message.calls[0].arguments).unwrap(),
        json!({"command":"echo hello"})
    );
    assert_eq!(message.provider_state.unwrap().items, items);
}
#[test]
fn completion_mismatch_diagnostics_include_structure_without_sensitive_payloads() {
    let mut decoder = Decoder::new(DecoderOptions {
        protocol: API.into(),
        model: "test-model".into(),
        ..Default::default()
    });
    let items = [
        json!({"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"private-signature"}),
        json!({"type":"function_call","id":"fc_1","call_id":"call_1","name":"bash","arguments":"private-arguments"}),
        json!({"type":"message","id":"msg_1","role":"assistant","status":"completed","content":[{"type":"output_text","text":"private-text"}]}),
    ];
    for (index, item) in items.iter().enumerate() {
        decoder
            .decode(json!({"type":"response.output_item.done","output_index":index,"item":item}))
            .unwrap();
    }
    let response = json!({
        "id":"resp_1", "status":"completed", "output":[items[2]],
        "headers":{"authorization":"private-header"}, "extra":"private-top-level"
    });
    for kind in ["response.completed", "response.done"] {
        let diagnostic = decoder.completion_diagnostics(kind, &response);
        assert_eq!(diagnostic["protocol"], API);
        assert_eq!(diagnostic["model"], "test-model");
        assert_eq!(diagnostic["eventType"], kind);
        assert_eq!(diagnostic["responseId"], "resp_1");
        assert_eq!(diagnostic["responseStatus"], "completed");
        assert_eq!(diagnostic["receivedCount"], 3);
        assert_eq!(diagnostic["receivedMaxIndex"], 2);
        assert_eq!(diagnostic["finalCount"], 1);
        assert_eq!(diagnostic["receivedEntries"][0]["type"], "reasoning");
        assert_eq!(diagnostic["receivedEntries"][1]["callId"], "call_1");
        assert_eq!(diagnostic["receivedEntries"][2]["index"], 2);
        assert_eq!(diagnostic["receivedEntries"][2]["id"], "msg_1");
        assert_eq!(diagnostic["receivedEntries"][2]["done"], true);
        assert_eq!(diagnostic["finalEntries"][0]["index"], 0);
        assert_eq!(diagnostic["finalEntries"][0]["id"], "msg_1");
        assert!(!diagnostic.to_string().contains("private-"));
        let error = decoder
            .decode(json!({"type":kind,"response":response}))
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Responses completion omitted output items"
        );
    }
}
#[test]
fn completion_diagnostics_bound_entry_lists_but_keep_counts_and_max_index() {
    let mut decoder = Decoder::default();
    let mut items = Vec::new();
    for index in 0..130 {
        let item = json!({"type":"message","id":format!("msg_{index}"),"content":[]});
        decoder.slots.insert(
            index,
            Slot {
                item: item.clone(),
                ..Slot::default()
            },
        );
        items.push(item);
    }
    let diagnostic = decoder.completion_diagnostics(
        "response.completed",
        &json!({"status":"completed","output":items}),
    );
    assert_eq!(diagnostic["receivedCount"], 130);
    assert_eq!(diagnostic["receivedMaxIndex"], 129);
    assert_eq!(diagnostic["finalCount"], 130);
    assert_eq!(diagnostic["receivedEntries"].as_array().unwrap().len(), 64);
    assert_eq!(diagnostic["finalEntries"].as_array().unwrap().len(), 64);
}
#[test]
fn duplicate_tool_call_ids_and_nested_api_errors_are_rejected() {
    let mut decoder = Decoder::default();
    decoder
        .decode(json!({"type":"response.output_item.added","output_index":0,"item":function()}))
        .unwrap();
    assert!(
        decoder
            .decode(json!({"type":"response.output_item.added","output_index":1,"item":function()}))
            .is_err()
    );
    let error = Decoder::default()
        .response(json!({"status":"completed","output":[],"error":{"message":"private-token"}}))
        .unwrap_err();
    assert!(!format!("{error:#}").contains("private-token"));
}
#[test]
fn unknown_incomplete_reasons_are_not_reported_as_success_or_length() {
    let events = Decoder::default()
        .response(
            json!({"status":"incomplete","output":[],"incomplete_details":{"reason":"unknown"}}),
        )
        .unwrap();
    assert!(matches!(
        events.last(),
        Some(StreamEvent::Finish(FinishReason::Other(_)))
    ));
}
#[test]
fn opaque_native_fields_survive_sdk_request_encoding_but_not_protocol_switches() {
    let models: crate::core::config::Models =
        serde_json::from_str(include_str!("../../../assets/models.example.json")).unwrap();
    let provider = &models.providers[API];
    let selection = Selection {
        provider: API.into(),
        model: provider.models[0].clone(),
        thinking: "off".into(),
    };
    let mut session = Session::new(std::path::Path::new("/tmp"), &selection, String::new());
    let mut decoder = Decoder::new(DecoderOptions {
        protocol: API.into(),
        model: selection.model.id.clone(),
        source: source(provider),
        ..Default::default()
    });
    let mut message = Message::assistant();
    for event in decoder.response(json!({"status":"completed","output":[{"type":"reasoning","summary":[],"encrypted_content":"signature","future_signature_metadata":{"key":"opaque"}}]})).unwrap() {
        super::super::apply_event(&mut message, &event).unwrap();
    }
    session.messages.push(message);
    let native = super::super::test_support::encoded_request(&session, &selection, provider);
    assert_eq!(
        native["input"][0]["future_signature_metadata"],
        json!({"key":"opaque"})
    );
    let mut foreign = provider.clone();
    foreign.api = "openai-completions".into();
    let chat = super::super::test_support::encoded_request(&session, &selection, &foreign);
    assert!(!chat.to_string().contains("signature"));
}
