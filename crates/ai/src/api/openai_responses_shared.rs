mod streaming;

use std::collections::HashMap;

use indexmap::IndexSet;
use pixy_identity::PROVIDER_TOOL_LOAD_CALL_ID_PREFIX;
use serde_json::{Value, json};

use crate::{
    api::{
        constrained_sampling::{resolve_grammar, strict_tool_parameters},
        transform_messages::{developer_message_role, transform_messages_with},
    },
    providers::compat_schema::{HistoryCompat, OpenAICompletionsCompat, ResponsesToolCallIds},
    types::{
        AssistantContent, AssistantMessage, Content, ImageContent, InputContent, InputModality,
        Message, Model, StreamError, Tool, TranscriptContext,
    },
    utils::{
        hash::short_hash,
        text::{content_text, get_system_message_text, render_system_message_update},
        transcript::{TranscriptToolSupport, resolve_transcript_tools},
    },
};

pub(super) use streaming::{ResponsesStream, append_diagnostic, finish_stream, new_output};

pub(super) struct ResponsesCompat<'a> {
    pub flags: Option<&'a OpenAICompletionsCompat>,
    pub mid_convo: bool,
    pub grammar: bool,
    pub strict: bool,
    pub max_output: bool,
    pub mid_effort: bool,
    pub long_cache: bool,
    pub explicit_cache: bool,
    tool_call_ids: ResponsesToolCallIds,
}

impl<'a> ResponsesCompat<'a> {
    pub fn new(model: &'a Model, codex: bool) -> Self {
        let flags = model.compat.as_ref();
        Self {
            flags,
            tool_call_ids: HistoryCompat::for_provider(&model.provider).responses_tool_call_ids,
            mid_convo: flags
                .and_then(|c| c.supports_mid_convo_system_messages)
                .unwrap_or(false),
            grammar: flags
                .and_then(|c| c.supports_openai_grammar_tools)
                .unwrap_or(false),
            strict: flags.and_then(|c| c.supports_strict_mode).unwrap_or(codex),
            max_output: flags
                .and_then(|c| c.supports_max_output_tokens)
                .unwrap_or(true),
            mid_effort: flags
                .and_then(|c| c.supports_mid_convo_effort)
                .unwrap_or(false),
            long_cache: flags
                .and_then(|c| c.supports_long_cache_retention)
                .unwrap_or(true),
            explicit_cache: flags
                .and_then(|c| c.supports_explicit_prompt_cache_mode)
                .unwrap_or(false),
        }
    }
}

pub(super) struct ResponsesPrompt {
    pub input: Vec<Value>,
    pub tools: Vec<Value>,
    pub effort_baseline: Option<String>,
}

pub(super) fn prepare_responses_prompt(
    model: &Model,
    context: &TranscriptContext,
    compat: &ResponsesCompat<'_>,
    grammar: &HashMap<String, String>,
    effort: Option<&str>,
    codex: bool,
) -> Result<ResponsesPrompt, StreamError> {
    let changes = compat.mid_convo
        && compat
            .flags
            .and_then(|c| c.supports_additional_tools)
            .unwrap_or(false);
    let search = compat
        .flags
        .and_then(|c| c.supports_tool_search)
        .unwrap_or(false);
    let support = if changes {
        TranscriptToolSupport::Changes
    } else {
        search.into()
    };
    let transcript = resolve_transcript_tools(&context.messages, support);
    let tools = convert_tools(
        transcript.request_tools.iter().map(AsRef::as_ref),
        compat,
        codex,
        false,
    )?;
    let folded_system_messages = transcript.folded_system_messages;
    let instruction_role =
        if model.reasoning && compat.flags.and_then(|c| c.supports_developer_role) != Some(false) {
            "developer"
        } else {
            "system"
        };
    let mut input = Vec::new();
    let mut effort_updates = EffortUpdates::new(codex);
    let mut unavailable = IndexSet::new();
    let mut declared_additional = false;
    let mut message_index = 0;
    let mut system_index = 0;
    let messages = transform_messages_with(&context.messages, model, |id, model, source| {
        normalize_tool_call_id(id, model, source, compat.tool_call_ids)
    });

    for (source_index, message) in messages.iter().enumerate() {
        let leading = source_index == 0 && matches!(message, Message::System(_));
        match message {
            Message::System(message) => {
                let mut text = if leading {
                    get_system_message_text(message)
                } else {
                    render_system_message_update(message)
                };
                if system_index >= folded_system_messages {
                    for tool in &message.tools_added {
                        unavailable.shift_remove(tool.name.as_str());
                    }
                    if !message.tools_added.is_empty() {
                        let declarations = convert_tools(
                            message.tools_added.iter().map(AsRef::as_ref),
                            compat,
                            codex,
                            !changes,
                        )?;
                        if changes {
                            if declared_additional {
                                input.push(json!({"role": instruction_role, "content": incremental_tools_notice(&unavailable)}));
                            }
                            declared_additional = true;
                            input.push(json!({"type": "additional_tools", "role": "developer", "tools": declarations}));
                        } else {
                            let names: Vec<_> = message
                                .tools_added
                                .iter()
                                .map(|tool| tool.name.as_str())
                                .collect();
                            let id = format!(
                                "{PROVIDER_TOOL_LOAD_CALL_ID_PREFIX}{}",
                                short_hash(&format!("system:{message_index}:{}", names.join(",")))
                            );
                            input.push(json!({
                                "type": "tool_search_call", "call_id": id, "execution": "client", "status": "completed",
                                "arguments": {"query": names.join(" "), "limit": names.len()},
                            }));
                            input.push(json!({
                                "type": "tool_search_output", "call_id": id, "execution": "client",
                                "status": "completed", "tools": declarations,
                            }));
                        }
                    }
                    let removed: Vec<_> = message
                        .tools_removed
                        .iter()
                        .filter(|tool| {
                            !message
                                .tools_added
                                .iter()
                                .any(|added| added.name == tool.name)
                        })
                        .map(|tool| tool.name.as_str())
                        .collect();
                    if !removed.is_empty() {
                        if !text.is_empty() {
                            text.push_str("\n\n");
                        }
                        text.push_str(
                            "The following tools are no longer available. Do not call them:",
                        );
                        for name in removed {
                            text.push_str("\n- ");
                            text.push_str(name);
                            unavailable.insert(name);
                        }
                    }
                }
                system_index += 1;
                if !text.is_empty() {
                    input.push(json!({"role": instruction_role, "content": text}));
                }
            }
            Message::Developer(message)
                if developer_message_role(
                    message.host_context,
                    instruction_role,
                    compat.mid_convo,
                ) != "user" =>
            {
                let text = content_text(&message.content);
                if !text.is_empty() {
                    input.push(json!({"role": instruction_role, "content": text}));
                }
            }
            Message::User(message) | Message::Developer(message) => {
                let content = match &message.content {
                    Content::Text(text) => vec![input_text(text)],
                    Content::Blocks(blocks) => blocks
                        .iter()
                        .map(|block| match block {
                            InputContent::Text(block) => input_text(&block.text),
                            InputContent::Image(block) => input_image(block),
                        })
                        .collect::<Vec<_>>(),
                };
                if content.is_empty() {
                    continue;
                }
                input.push(json!({"role": "user", "content": content}));
            }
            Message::Assistant(message) => {
                let output = assistant_items(model, message, message_index, grammar)?;
                if output.is_empty() {
                    continue;
                }
                if effort.is_some()
                    && same_model(model, message)
                    && let Some(previous) = message
                        .metadata
                        .get("providerThinkingLevel")
                        .and_then(Value::as_str)
                {
                    effort_updates.push(&mut input, previous);
                }
                input.extend(output);
            }
            Message::ToolResult(message) => {
                let ty = if grammar.contains_key(&message.tool_name) {
                    "custom_tool_call_output"
                } else {
                    "function_call_output"
                };
                input.push(json!({
                    "type": ty,
                    "call_id": call_id(&message.tool_call_id),
                    "output": tool_result(model, &message.content),
                }));
            }
        }
        if !leading {
            message_index += 1;
        }
    }
    if let Some(effort) = effort {
        effort_updates.push(&mut input, effort);
    }
    Ok(ResponsesPrompt {
        input,
        tools,
        effort_baseline: effort_updates.baseline,
    })
}

fn incremental_tools_notice(unavailable: &IndexSet<&str>) -> String {
    let mut notice = "This is an incremental tools update. Previously declared tools remain available unless explicitly marked unavailable. A tool declared again here is available again, and its latest definition replaces the earlier one.".to_owned();
    if !unavailable.is_empty() {
        notice.push_str("\nStill unavailable: ");
        notice.push_str(&unavailable.iter().copied().collect::<Vec<_>>().join(", "));
        notice.push('.');
    }
    notice
}

struct EffortUpdates {
    codex: bool,
    baseline: Option<String>,
    previous: Option<String>,
}

impl EffortUpdates {
    fn new(codex: bool) -> Self {
        Self {
            codex,
            baseline: None,
            previous: None,
        }
    }

    fn push(&mut self, input: &mut Vec<Value>, effort: &str) {
        if self.codex {
            if self.previous.as_deref() == Some(effort) {
                return;
            }
            self.previous = Some(effort.into());
            if self.baseline.is_none() {
                self.baseline = Some(effort.into());
                return;
            }
        }
        input.push(json!({"type": "configuration_update", "reasoning": {"effort": effort}}));
    }
}

fn normalize_id_part(id: &str) -> String {
    id.encode_utf16()
        .take(64)
        .map(|unit| match u8::try_from(unit) {
            Ok(byte) if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') => {
                char::from(byte)
            }
            _ => '_',
        })
        .collect::<String>()
        .trim_end_matches('_')
        .into()
}

fn normalize_tool_call_id(
    id: &str,
    model: &Model,
    source: &AssistantMessage,
    policy: ResponsesToolCallIds,
) -> String {
    let mut parts = id.split('|');
    let call = normalize_id_part(parts.next().unwrap_or_default());
    if !policy.uses_separate_item_id(&model.api) {
        return normalize_id_part(id);
    }
    let Some(item) = parts.next() else {
        return call;
    };
    let mut item = if source.provider != model.provider || source.api != model.api {
        format!("fc_{}", short_hash(item))
    } else {
        normalize_id_part(item)
    };
    if !item.starts_with("fc_") {
        item = normalize_id_part(&format!("fc_{item}"));
    }
    format!("{call}|{item}")
}

fn same_model(model: &Model, message: &AssistantMessage) -> bool {
    message.provider == model.provider && message.api == model.api && message.model == model.id
}

fn call_id(id: &str) -> &str {
    id.split_once('|').map_or(id, |(call, _)| call)
}

fn parse_text_signature(signature: &str) -> (String, Option<String>) {
    if signature.starts_with('{')
        && let Ok(value) = serde_json::from_str::<Value>(signature)
        && value["v"] == 1
        && let Some(id) = value["id"].as_str()
    {
        let phase = value["phase"]
            .as_str()
            .filter(|&phase| matches!(phase, "commentary" | "final_answer"));
        return (id.into(), phase.map(str::to_owned));
    }
    (signature.into(), None)
}

fn assistant_items(
    model: &Model,
    message: &AssistantMessage,
    index: usize,
    grammar: &HashMap<String, String>,
) -> Result<Vec<Value>, StreamError> {
    let mut items = Vec::new();
    let mut text_index = 0;
    let different_model =
        message.provider == model.provider && message.api == model.api && message.model != model.id;
    for block in &message.content {
        match block {
            AssistantContent::Thinking(block) => {
                if let Some(signature) = block
                    .thinking_signature
                    .as_deref()
                    .filter(|text| !text.is_empty())
                {
                    items.push(
                        serde_json::from_str(signature)
                            .map_err(|error| StreamError::new(error.to_string()))?,
                    );
                }
            }
            AssistantContent::Text(block) => {
                let (mut id, phase) = block
                    .text_signature
                    .as_deref()
                    .map(parse_text_signature)
                    .unwrap_or_default();
                if id.is_empty() {
                    id = if text_index == 0 {
                        format!("msg_pi_{index}")
                    } else {
                        format!("msg_pi_{index}_{text_index}")
                    };
                } else if id.encode_utf16().count() > 64 {
                    id = format!("msg_{}", short_hash(&id));
                }
                text_index += 1;
                let mut item = json!({
                    "type": "message", "role": "assistant",
                    "content": [{"type": "output_text", "text": block.text, "annotations": []}],
                    "status": "completed", "id": id,
                });
                if let Some(phase) = phase {
                    item["phase"] = json!(phase);
                }
                items.push(item);
            }
            AssistantContent::ToolCall(block) => {
                let custom = grammar.get(&block.name);
                let (ty, prefix) = if custom.is_some() {
                    ("custom_tool_call", "ctc_")
                } else {
                    ("function_call", "fc_")
                };
                let mut item = json!({"type": ty});
                if !different_model
                    && let Some(id) = block
                        .id
                        .split('|')
                        .nth(1)
                        .filter(|id| id.starts_with(prefix))
                {
                    item["id"] = json!(id);
                }
                item["call_id"] = json!(call_id(&block.id));
                item["name"] = json!(block.name);
                item["status"] = json!("completed");
                if same_model(model, message)
                    && let Some(namespace) = &block.namespace
                {
                    item["namespace"] = json!(namespace);
                }
                if let Some(property) = custom {
                    let input = block.arguments[property].as_str().ok_or_else(|| StreamError::new(format!(
                        "Grammar tool call \"{}\" requires argument \"{property}\" to be a string.", block.name
                    )))?;
                    item["input"] = json!(input);
                } else {
                    item["arguments"] = json!(json_stringify(&block.arguments));
                }
                items.push(item);
            }
        }
    }
    Ok(items)
}

fn input_text(text: &str) -> Value {
    json!({"type": "input_text", "text": text})
}

fn input_image(image: &ImageContent) -> Value {
    json!({"type": "input_image", "detail": "auto", "image_url": format!("data:{};base64,{}", image.mime_type, image.data)})
}

fn tool_result(model: &Model, content: &[InputContent]) -> Value {
    let mut text = Vec::new();
    let mut images = Vec::new();
    for block in content {
        match block {
            InputContent::Text(block) => text.push(block.text.as_str()),
            InputContent::Image(block) => images.push(block),
        }
    }
    let text = text.join("\n");
    let has_text = !text.trim().is_empty();
    if images.is_empty() || !model.input.contains(&InputModality::Image) {
        return json!(if has_text {
            &text
        } else if images.is_empty() {
            "(no tool output)"
        } else {
            "(see attached image)"
        });
    }
    let output: Vec<_> = has_text
        .then(|| input_text(&text))
        .into_iter()
        .chain(images.into_iter().map(input_image))
        .collect();
    json!(output)
}

fn convert_tools<'a>(
    tools: impl Iterator<Item = &'a Tool>,
    compat: &ResponsesCompat<'_>,
    codex: bool,
    search: bool,
) -> Result<Vec<Value>, StreamError> {
    tools.map(|tool| {
        let mut value = if let Some(grammar) = resolve_grammar(tool, compat.grammar)? {
            json!({
                "type": "custom", "name": tool.name, "description": tool.description,
                "format": {"type": "grammar", "syntax": grammar.syntax, "definition": grammar.definition},
            })
        } else {
            let strict = strict_tool_parameters(tool, compat.strict)?;
            let strict_flag = if strict.is_some() { json!(true) } else if codex { Value::Null } else { json!(false) };
            let mut value = json!({
                "type": "function", "name": tool.name, "description": tool.description,
                "parameters": strict.as_ref().unwrap_or(&tool.parameters),
            });
            if search {
                value["defer_loading"] = json!(true);
            }
            if compat.strict {
                value["strict"] = strict_flag;
            }
            return Ok(value);
        };
        if search {
            value["defer_loading"] = json!(true);
        }
        Ok(value)
    }).collect()
}

pub(super) fn json_stringify(value: &Value) -> String {
    fn numeric_key(key: &str) -> Option<u32> {
        if key.starts_with('0') && key != "0" || !key.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        key.parse::<u32>().ok().filter(|&index| index != u32::MAX)
    }

    fn append(output: &mut String, value: &Value) {
        match value {
            Value::Number(number) => {
                let number = number.as_f64().unwrap_or(0.0);
                output.push_str(ryu_js::Buffer::new().format_finite(number));
            }
            Value::Array(items) => {
                output.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index != 0 {
                        output.push(',');
                    }
                    append(output, item);
                }
                output.push(']');
            }
            Value::Object(fields) => {
                output.push('{');
                let mut numeric: Vec<_> = fields
                    .iter()
                    .filter_map(|(key, value)| numeric_key(key).map(|index| (index, key, value)))
                    .collect();
                numeric.sort_unstable_by_key(|&(index, _, _)| index);
                let named = fields.iter().filter(|(key, _)| numeric_key(key).is_none());
                for (index, (key, value)) in numeric
                    .into_iter()
                    .map(|(_, key, value)| (key, value))
                    .chain(named)
                    .enumerate()
                {
                    if index != 0 {
                        output.push(',');
                    }
                    output.push_str(&json!(key).to_string());
                    output.push(':');
                    append(output, value);
                }
                output.push('}');
            }
            _ => output.push_str(&value.to_string()),
        }
    }

    let mut serialized = String::new();
    append(&mut serialized, value);
    serialized
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::ported_tests::{context, model};

    fn responses_input_without_inline_system_messages(message: Value) -> Vec<Value> {
        let context = context(json!({
            "messages": [
                {"role": "user", "content": "Request", "timestamp": 1},
                message
            ]
        }));
        let model = model(json!({
            "api": "openai-codex-responses",
            "reasoning": true,
            "compat": {"supportsMidConvoSystemMessages": false}
        }));
        let compat = ResponsesCompat::new(&model, true);
        prepare_responses_prompt(&model, &context, &compat, &HashMap::new(), None, true)
            .unwrap()
            .input
    }

    #[test]
    fn ordinary_developer_message_can_start_with_host_context_tag() {
        let text = "<host_context>Ordinary developer instructions</host_context>";
        let input = responses_input_without_inline_system_messages(
            json!({"role": "developer", "content": text, "timestamp": 2}),
        );
        assert_eq!(input[1], json!({"role": "developer", "content": text}));
    }

    #[test]
    fn host_context_uses_user_routing_independently_of_rendered_tag() {
        for text in ["<host_context>Environment</host_context>", "Environment"] {
            let input = responses_input_without_inline_system_messages(
                json!({"role": "developer", "content": text, "timestamp": 2, "hostContext": true}),
            );
            assert_eq!(
                input[1],
                json!({"role": "user", "content": [{"type": "input_text", "text": text}]})
            );
        }
    }

    #[test]
    fn host_context_uses_developer_only_when_inline_updates_are_supported() {
        let environment = "<host_context>Environment</host_context>";
        let harness = "<host_context>Harness</host_context>";
        let context = context(json!({
            "systemPrompt": "Static preamble",
            "messages": [
                {"role": "developer", "content": environment, "timestamp": 1, "hostContext": true},
                {"role": "developer", "content": harness, "timestamp": 2, "hostContext": true},
                {"role": "user", "content": "Request", "timestamp": 3}
            ]
        }));
        for mid_convo in [true, false] {
            let model = model(json!({
                "api": "openai-codex-responses",
                "reasoning": true,
                "compat": {"supportsMidConvoSystemMessages": mid_convo}
            }));
            let compat = ResponsesCompat::new(&model, true);
            let prompt =
                prepare_responses_prompt(&model, &context, &compat, &HashMap::new(), None, true)
                    .unwrap();
            assert_eq!(
                prompt.input[0],
                json!({"role": "developer", "content": "Static preamble"})
            );
            for (item, text) in prompt.input[1..3].iter().zip([environment, harness]) {
                let expected = if mid_convo {
                    json!({"role": "developer", "content": text})
                } else {
                    json!({"role": "user", "content": [{"type": "input_text", "text": text}]})
                };
                assert_eq!(*item, expected);
            }
        }
    }
}
