use super::*;
use async_openai::types::responses::{
    CreateResponse, CustomGrammarFormatParam, CustomToolParam, CustomToolParamFormat, FunctionTool,
    GrammarSyntax, IncludeEnum, Tool,
};
use std::collections::BTreeSet;

pub(super) fn tool_definition(tool: &Declaration, grammar: bool, deferred: bool) -> Value {
    let deferred = deferred.then_some(true);
    let definition = if grammar && let Some(grammar) = &tool.grammar {
        Tool::Custom(CustomToolParam {
            name: tool.name.clone(),
            description: Some(tool.description.clone()),
            defer_loading: deferred,
            format: CustomToolParamFormat::Grammar(CustomGrammarFormatParam {
                syntax: if grammar.syntax == "regex" {
                    GrammarSyntax::Regex
                } else {
                    GrammarSyntax::Lark
                },
                definition: grammar.definition.clone(),
            }),
            ..Default::default()
        })
    } else {
        Tool::Function(FunctionTool {
            name: tool.name.clone(),
            description: Some(tool.description.clone()),
            parameters: Some(tool.parameters.clone()),
            strict: Some(false),
            defer_loading: deferred,
            ..Default::default()
        })
    };
    serde_json::to_value(definition).expect("Serializable SDK tool declaration")
}
fn call_id(id: &str) -> String {
    if !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
    {
        id.into()
    } else {
        format!("call_{:x}", Sha256::digest(id.as_bytes()))[..64].into()
    }
}
fn call_item(
    call: &ToolCall,
    original: Option<&Value>,
    properties: &BTreeMap<String, String>,
) -> Value {
    let input = properties.get(&call.name).and_then(|property| {
        serde_json::from_str::<Value>(&call.arguments).ok()?[property]
            .as_str()
            .map(String::from)
    });
    let mut item = if let Some(input) = input {
        json!({"type":"custom_tool_call","call_id":call_id(&call.id),"name":call.name,"input":input})
    } else {
        json!({"type":"function_call","call_id":call_id(&call.id),"name":call.name,"arguments":call.arguments})
    };
    if let Some(original) = original
        && original["type"] == item["type"]
    {
        for key in ["id", "namespace", "status"] {
            if let Some(value) = original.get(key) {
                item[key] = value.clone();
            }
        }
    }
    item
}
pub(super) fn build(
    request: &CompletionRequest,
    context: &DecoderOptions,
    caps: Capabilities,
) -> Result<PreparedRequest> {
    let current = request.current_tools();
    let mut seen: BTreeSet<_> = request.tools.iter().map(|tool| tool.name.clone()).collect();
    let additive = request.inputs.iter().all(|input| {
        if let Input::Instructions { added, removed, .. } = input {
            removed.is_empty() && added.iter().all(|tool| seen.insert(tool.name.clone()))
        } else {
            true
        }
    });
    let anchored = caps.context_updates && additive && (caps.additional_tools || caps.tool_search);
    let request_tools = if anchored { &request.tools } else { &current };
    let properties: BTreeMap<_, _> = current
        .iter()
        .filter_map(|tool| {
            caps.grammar_tools
                .then_some(tool.grammar.as_ref())
                .flatten()
                .map(|grammar| (tool.name.clone(), grammar.input_property.clone()))
        })
        .collect();
    let instruction_role =
        if request.reasoning.is_some() && request.compat.supports_developer_role != Some(false) {
            "developer"
        } else {
            "system"
        };
    let mut instructions = if caps.context_updates {
        String::new()
    } else {
        request.instructions().into()
    };
    let mut input = Vec::new();
    let mut formats = BTreeMap::new();
    for (index, message) in request.inputs.iter().enumerate() {
        match message {
            Input::Instructions { text, added, .. } => {
                if index == 0 && caps.context_updates { instructions = text.clone(); }
                if anchored && !added.is_empty() {
                    if caps.additional_tools {
                        input.push(json!({"type":"additional_tools","role":"developer","tools":added.iter().map(|tool| tool_definition(tool, caps.grammar_tools, false)).collect::<Vec<_>>()}));
                    } else {
                        let names: Vec<_> = added.iter().map(|tool| &tool.name).collect();
                        let id = format!("sparrow_tool_load_{:x}", Sha256::digest(format!("{index}:{names:?}")));
                        let id = &id[..64];
                        input.push(json!({"type":"tool_search_call","call_id":id,"execution":"client","status":"completed","arguments":{"query":names.iter().map(|name| name.as_str()).collect::<Vec<_>>().join(" "),"limit":names.len()}}));
                        input.push(json!({"type":"tool_search_output","call_id":id,"execution":"client","status":"completed","tools":added.iter().map(|tool| tool_definition(tool, caps.grammar_tools, true)).collect::<Vec<_>>()}));
                    }
                }
                if caps.context_updates && index > 0 && !text.is_empty() { input.push(json!({"role":instruction_role,"content":text})); }
            }
            Input::User(parts) => input.push(json!({"role":"user","content":parts.iter().map(|part| match part {
                Content::Text(text) => json!({"type":"input_text","text":text}),
                Content::Image { url, detail } => json!({"type":"input_image","detail":detail,"image_url":url}),
            }).collect::<Vec<_>>()})),
            Input::Assistant { text, calls, state, .. } => {
                let replay = state.as_ref().filter(|output| output.protocol == context.protocol && output.model == context.model && output.source == context.source)
                    .map(|output| &output.items).filter(|items| !items.is_empty());
                if let Some(items) = replay {
                    let mut replayed = Vec::new();
                    let mut remapped = false;
                    for original in items {
                        if matches!(original["type"].as_str(), Some("function_call" | "custom_tool_call")) {
                            let call = calls.iter().find(|call| original["call_id"] == call.id).context("Provider state does not match normalized tool calls")?;
                            let item = call_item(call, Some(original), &properties);
                            remapped |= ["type","call_id","name","input","arguments"].iter().any(|key| item.get(*key) != original.get(*key));
                            formats.insert(call_id(&call.id), item["type"] == "custom_tool_call");
                            replayed.push(item);
                        } else { replayed.push(original.clone()); }
                    }
                    if remapped {
                        replayed.retain(|item| item["type"] != "reasoning");
                        for item in &mut replayed { if let Some(object) = item.as_object_mut() { object.shift_remove("id"); } }
                    }
                    input.extend(replayed);
                } else {
                    if !text.is_empty() { input.push(json!({"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":text,"annotations":[]}]})); }
                    for call in calls {
                        let item = call_item(call, None, &properties);
                        formats.insert(call_id(&call.id), item["type"] == "custom_tool_call");
                        input.push(item);
                    }
                }
            }
            Input::ToolResult { id, text: output } => {
                let id = call_id(id);
                input.push(json!({"type":if formats.get(&id) == Some(&true) { "custom_tool_call_output" } else { "function_call_output" },"call_id":id,"output":output}));
            }
        }
    }
    let mut body = serde_json::to_value(CreateResponse {
        model: Some(request.model.clone()),
        store: Some(false),
        stream: Some(true),
        instructions: Some(instructions),
        include: Some(vec![IncludeEnum::ReasoningEncryptedContent]),
        ..Default::default()
    })?;
    // Native replay is intentionally opaque: never drop signed or additive fields
    // by deserializing and re-serializing the entire history through SDK enums.
    body["input"] = json!(input);
    body["max_output_tokens"] = json!(request.max_output_tokens);
    if request.compat.supports_store == Some(false) {
        body.as_object_mut().unwrap().shift_remove("store");
    }
    if !request_tools.is_empty() {
        body["tools"] = json!(
            request_tools
                .iter()
                .map(|tool| tool_definition(tool, caps.grammar_tools, false))
                .collect::<Vec<_>>()
        );
        body["tool_choice"] = json!("auto");
        body["parallel_tool_calls"] = json!(true);
    }
    if let Some(key) = &request.cache_key {
        body["prompt_cache_key"] = json!(key);
    }
    if let Some(effort) = request.reasoning.as_deref()
        && request.compat.supports_reasoning_effort != Some(false)
    {
        body["reasoning"] =
            json!({"effort":if effort == "off" { "none" } else { effort },"summary":"auto"});
    }
    for (key, value) in &request.extensions {
        ensure!(
            !body.as_object().unwrap().contains_key(key),
            "Extension overrides a protocol field"
        );
        body[key] = value.clone();
    }
    let mut decoder = context.clone();
    decoder.grammar_properties = properties;
    Ok(PreparedRequest {
        protocol: "openai-responses",
        model: request.model.clone(),
        body,
        decoder,
    })
}
