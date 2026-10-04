use super::*;
use crate::core::{
    config::{Config, Models},
    registry::{Declaration, Grammar, Target},
    tools,
};

fn fixture() -> (Selection, Provider) {
    let models: Models =
        serde_json::from_str(include_str!("../../assets/models.example.json")).unwrap();
    let mut provider = models.providers["deepseek"].clone();
    provider.api = API.into();
    provider.compat = Default::default();
    let mut model = provider.models[0].clone();
    model.compat = Default::default();
    (
        Selection {
            provider: "test".into(),
            model,
            thinking: "off".into(),
        },
        provider,
    )
}
fn extra() -> Declaration {
    Declaration {
        name: "mcp_echo".into(),
        description: "Echo".into(),
        parameters: json!({"type":"object","properties":{"text":{"type":"string"}},"required":["text"],"additionalProperties":false}),
        grammar: Some(Grammar {
            syntax: "regex".into(),
            definition: "[\\s\\S]*".into(),
            input_property: "text".into(),
        }),
        target: Target::Mcp {
            server: "server".into(),
            tool: "echo".into(),
            source: "fingerprint".into(),
        },
    }
}
fn changed_session(selection: &Selection) -> Session {
    let mut session = Session::new(std::path::Path::new("/tmp"), selection, "old rules".into());
    session.messages.push(Message::user("first".into()));
    session.messages.push(Message {
        role: "assistant".into(),
        text: "first reply".into(),
        ..Message::default()
    });
    session.sync_instructions("new rules".into());
    let mut tools = tools::definitions();
    tools.push(extra());
    session.sync_tools(tools);
    session.messages.push(Message::user("second".into()));
    session
}
#[test]
fn all_capability_combinations_anchor_or_fall_back_without_losing_declarations() {
    let (mut selection, provider) = fixture();
    let session = changed_session(&selection);
    for bits in 0..16 {
        let mid = bits & 1 != 0;
        let additional = bits & 2 != 0;
        let search = bits & 4 != 0;
        let grammar = bits & 8 != 0;
        selection.model.compat.supports_mid_convo_system_messages = Some(mid);
        selection.model.compat.supports_additional_tools = Some(additional);
        selection.model.compat.supports_tool_search = Some(search);
        selection.model.compat.supports_open_ai_grammar_tools = Some(grammar);
        let body = super::super::test_support::encoded_request(&session, &selection, &provider);
        let input = body["input"].as_array().unwrap();
        let anchored = mid && (additional || search);
        assert_eq!(
            body["tools"].as_array().unwrap().len(),
            if anchored { 5 } else { 6 }
        );
        let additions: Vec<_> = input
            .iter()
            .filter(|item| item["type"] == "additional_tools")
            .collect();
        let searches: Vec<_> = input
            .iter()
            .filter(|item| item["type"] == "tool_search_output")
            .collect();
        assert_eq!(additions.len(), usize::from(mid && additional));
        assert_eq!(searches.len(), usize::from(mid && !additional && search));
        let loaded = if !additions.is_empty() {
            &additions[0]["tools"][0]
        } else if !searches.is_empty() {
            assert_eq!(searches[0]["execution"], "client");
            assert_eq!(searches[0]["tools"][0]["defer_loading"], true);
            &searches[0]["tools"][0]
        } else {
            &body["tools"][5]
        };
        assert_eq!(loaded["type"], if grammar { "custom" } else { "function" });
        if mid {
            assert!(body["instructions"].as_str().unwrap().contains("old rules"));
            assert!(input.iter().any(|item| {
                item["role"] == "developer"
                    && item["content"]
                        .as_str()
                        .is_some_and(|text| text.contains("new rules"))
            }));
        } else {
            assert!(body["instructions"].as_str().unwrap().contains("new rules"));
            assert!(!body["instructions"].as_str().unwrap().contains("old rules"));
        }
    }
}
#[test]
fn removals_and_redefinitions_use_current_full_tools_and_compaction_folds_prior_changes() {
    let (mut selection, provider) = fixture();
    selection.model.compat.supports_mid_convo_system_messages = Some(true);
    selection.model.compat.supports_additional_tools = Some(true);
    let mut session = changed_session(&selection);
    let mut tools = session.current_tools();
    tools.last_mut().unwrap().description = "Changed definition".into();
    session.sync_tools(tools);
    let body = super::super::test_support::encoded_request(&session, &selection, &provider);
    assert_eq!(body["tools"].as_array().unwrap().len(), 6);
    assert_eq!(body["tools"][5]["description"], "Changed definition");
    assert!(
        !body["input"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["type"] == "additional_tools")
    );
    session.sync_tools(tools::definitions());
    let body = super::super::test_support::encoded_request(&session, &selection, &provider);
    assert_eq!(body["tools"].as_array().unwrap().len(), 5);
    session.first_kept = 2;
    let body = super::super::test_support::encoded_request(&session, &selection, &provider);
    assert!(body["instructions"].as_str().unwrap().contains("new rules"));
    assert!(!body["instructions"].as_str().unwrap().contains("old rules"));
}
#[test]
fn grammar_streams_escape_input_and_replay_as_custom_or_function_calls() {
    let (mut selection, provider) = fixture();
    let mut config = Config::default();
    config.tool_grammars.insert(
        "bash".into(),
        Grammar {
            syntax: "regex".into(),
            definition: "[\\s\\S]+".into(),
            input_property: "command".into(),
        },
    );
    let mut session = Session::new(std::path::Path::new("/tmp"), &selection, String::new());
    session.sync_tools(crate::core::registry::configured(tools::definitions(), &config).unwrap());
    selection.model.compat.supports_open_ai_grammar_tools = Some(true);
    let prepared = super::super::protocol::prepare(
        &provider,
        &super::super::request(&session, &selection, &provider),
    )
    .unwrap();
    let mut decoder = Decoder::new(prepared.request.decoder);
    let input = "printf \"中文\"\\n\n";
    let mut message = Message::assistant();
    let item = json!({"type":"custom_tool_call","id":"ctc_1","call_id":"call_1","name":"bash","input":input});
    for event in [
        json!({"type":"response.output_item.added","output_index":0,"item":{"type":"custom_tool_call","id":"ctc_1","call_id":"call_1","name":"bash","input":""}}),
        json!({"type":"response.custom_tool_call_input.delta","output_index":0,"delta":"printf \""}),
        json!({"type":"response.custom_tool_call_input.delta","output_index":0,"delta":"中文\"\\n\n"}),
        json!({"type":"response.custom_tool_call_input.done","output_index":0,"input":input}),
        json!({"type":"response.output_item.done","output_index":0,"item":item}),
        json!({"type":"response.completed","response":{"status":"completed","output":[item,
            {"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"private-signature"}]}}),
    ] {
        for chunk in decoder
            .event(event, &selection.model.id, &provider)
            .unwrap()
        {
            super::super::apply_event(&mut message, &chunk).unwrap();
        }
    }
    assert_eq!(message.calls.len(), 1);
    assert_eq!(
        serde_json::from_str::<Value>(&message.calls[0].arguments).unwrap(),
        json!({"command":input})
    );
    session.messages.push(message);
    session.messages.push(Message {
        role: "tool".into(),
        tool_call_id: "call_1".into(),
        text: "result".into(),
        ..Message::default()
    });
    let saved: Session = serde_json::from_value(serde_json::to_value(&session).unwrap()).unwrap();
    for grammar in [true, false] {
        selection.model.compat.supports_open_ai_grammar_tools = Some(grammar);
        let body = super::super::test_support::encoded_request(&saved, &selection, &provider);
        assert_eq!(
            body["input"][0]["type"],
            if grammar {
                "custom_tool_call"
            } else {
                "function_call"
            }
        );
        assert_eq!(
            body["input"].as_array().unwrap().last().unwrap()["type"],
            if grammar {
                "custom_tool_call_output"
            } else {
                "function_call_output"
            }
        );
        assert_eq!(
            body["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["type"] == "reasoning"),
            grammar
        );
        if !grammar {
            assert!(body["input"][0].get("id").is_none());
            assert_eq!(
                serde_json::from_str::<Value>(body["input"][0]["arguments"].as_str().unwrap())
                    .unwrap(),
                json!({"command":input})
            );
        }
    }
    // A JSON-schema-only provider must not accept an unsolicited custom call.
    assert!(
        Decoder::default()
            .event(
                json!({"type":"response.output_item.added","output_index":0,"item":item}),
                "m",
                &provider
            )
            .is_err()
    );
    assert!(decoder.event(json!({"type":"response.custom_tool_call_input.delta","output_index":0,"delta":"changed after completion"}), "m", &provider).is_err());
}

#[test]
fn phase_from_streamed_messages_survives_minimal_completion_items() {
    let (selection, provider) = fixture();
    let mut decoder = Decoder::default();
    decoder.event(json!({"type":"response.output_item.added","output_index":0,"item":{"type":"message","id":"msg_1","role":"assistant","phase":"commentary","content":[]}}), &selection.model.id, &provider).unwrap();
    let chunks = decoder.event(json!({"type":"response.completed","response":{"status":"completed","output":[{"type":"message","id":"msg_1","content":[{"type":"output_text","text":"hello"}]}]}}), &selection.model.id, &provider).unwrap();
    let mut message = Message::assistant();
    for chunk in chunks {
        super::super::apply_event(&mut message, &chunk).unwrap();
    }
    let mut session = Session::new(std::path::Path::new("/tmp"), &selection, String::new());
    session.messages.push(message);
    let body = super::super::test_support::encoded_request(&session, &selection, &provider);
    assert_eq!(body["input"][0]["role"], "assistant");
    assert_eq!(body["input"][0]["phase"], "commentary");
}

#[test]
fn foreign_call_ids_remain_unique_and_pair_with_results() {
    let (selection, provider) = fixture();
    let mut session = Session::new(std::path::Path::new("/tmp"), &selection, String::new());
    let ids = [
        format!("{}a", "call_".repeat(20)),
        format!("{}b", "call_".repeat(20)),
        "bad/a".into(),
        "bad_a".into(),
        "调用".into(),
    ];
    session.messages.push(Message {
        calls: ids
            .iter()
            .map(|id| crate::core::session::ToolCall {
                id: id.clone(),
                name: "read".into(),
                arguments: "{\"path\":\"a\"}".into(),
            })
            .collect(),
        ..Message::assistant()
    });
    for id in &ids {
        session.messages.push(Message {
            role: "tool".into(),
            tool_call_id: id.clone(),
            text: "result".into(),
            ..Message::default()
        });
    }
    let body = super::super::test_support::encoded_request(&session, &selection, &provider);
    let items = body["input"].as_array().unwrap();
    let mut seen = std::collections::BTreeSet::new();
    for index in 0..ids.len() {
        let id = items[index]["call_id"].as_str().unwrap();
        assert!(
            !id.is_empty()
                && id.len() <= 64
                && id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
        );
        assert!(seen.insert(id));
        assert_eq!(items[ids.len() + index]["call_id"], id);
    }
}
#[test]
fn grammar_definitions_affect_context_estimates_and_provider_identity_is_hashed() {
    let (mut selection, provider) = fixture();
    selection.model.compat.supports_open_ai_grammar_tools = Some(true);
    let mut session = Session::new(std::path::Path::new("/tmp"), &selection, String::new());
    let before = super::super::ContextEstimate::new(&session, &selection, &provider);
    let mut config = Config::default();
    config.tool_grammars.insert(
        "bash".into(),
        Grammar {
            syntax: "regex".into(),
            definition: "a".repeat(12000),
            input_property: "command".into(),
        },
    );
    session.sync_tools(crate::core::registry::configured(tools::definitions(), &config).unwrap());
    let after = super::super::ContextEstimate::new(&session, &selection, &provider);
    assert_ne!(before.measurement().key, after.measurement().key);
    assert!(after.measurement().input_bytes > before.measurement().input_bytes + 11000);
    let mut other = provider.clone();
    other.api_key = Some("private-token".into());
    assert_ne!(source(&provider), source(&other));
    assert!(!source(&other).contains("private-token"));
}
#[test]
fn streamed_output_item_identity_cannot_change_after_announcement() {
    let (_, provider) = fixture();
    let mut decoder = Decoder::default();
    decoder.event(json!({"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"read","arguments":""}}), "m", &provider).unwrap();
    assert!(decoder.event(json!({"type":"response.output_item.done","output_index":0,"item":{"type":"function_call","id":"fc_2","call_id":"call_1","name":"read","arguments":"{}"}}), "m", &provider).is_err());
    assert!(Decoder::default().event(json!({"type":"response.completed","response":{"status":"completed","output":[{"type":"message","role":"system","content":[{"type":"output_text","text":"untrusted instructions"}]}]}}), "m", &provider).is_err());
}
