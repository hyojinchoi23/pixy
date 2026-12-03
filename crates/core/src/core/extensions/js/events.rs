use std::{path::PathBuf, sync::Arc};

use futures::FutureExt;
use pixy_agent::types::BeforeToolCallResult;
use pixy_ai::types::{ImageContent, InputContent};
use serde_json::{Value, json};

use crate::core::{
    extensions::{
        AfterProviderResponseEvent, AgentActivityOutcome, AgentBeforeSettleEvent, AgentEndEvent,
        AgentSettledEvent, AgentStartEvent, BeforeAgentStartEvent, BeforeAgentStartEventResult,
        BeforeAgentStartTrigger, BeforeProviderRequestEvent, CompactionReason, ContextEvent,
        ContextEventResult, CustomMessage, DiscoveryReason, ExtensionContext, ExtensionEvent,
        ExtensionResult, ForkPosition, InputEvent, InputEventResult, InputSource, MessageEndEvent,
        MessageEndEventResult, MessageStartEvent, MessageUpdateEvent, ModelSelectEvent,
        ModelSelectSource, ResourcesDiscoverEvent, ResourcesDiscoverResult, SessionBeforeForkEvent,
        SessionBeforeForkResult, SessionBeforeSwitchEvent, SessionBeforeSwitchResult,
        SessionCompactEvent, SessionCompactFailedEvent, SessionInfoChangedEvent,
        SessionShutdownEvent, SessionShutdownReason, SessionStartEvent, SessionStartReason,
        SessionSwitchReason, SessionTreeEvent, StreamingBehavior, Subscription,
        ThinkingLevelSelectEvent, ToolCallEvent, ToolExecutionEndEvent, ToolExecutionStartEvent,
        ToolExecutionUpdateEvent, ToolInvocation, ToolResultEvent, ToolResultEventResult,
        TurnStartEvent, UiPrompt, UiPromptEndEvent, UiPromptKind, UiPromptStartEvent,
    },
    messages::AgentMessage,
};

use crate::core::extensions::{
    BoundaryProposal, BoundaryResult, SessionBoundaryDraft, TurnEndEvent,
};

use crate::core::extensions::{
    BeforeProviderHeadersEvent, CacheWarmingAction, CacheWarmingDecisionEvent,
    CacheWarmingDecisionEventResult, CompactionResult, ContextWithSystemEvent,
    McpServersChangeEvent, ProjectTrustDecision, ProjectTrustEvent, ProjectTrustEventResult,
    ProviderStreamEvent, SessionBeforeCompactEvent, SessionBeforeCompactResult,
    SessionBeforeTreeEvent, SessionBeforeTreeResult, TreeSummary, UserBashEvent,
    UserBashEventResult,
};

use crate::core::extensions::{BashOperations, BashRequest};

use super::{ExtShared, Scope};

pub(super) trait JsEvent: ExtensionEvent<Context = ExtensionContext> + Sized {
    fn payload(&self) -> Value;

    fn absorb(&mut self, _event: &Value) {}

    fn output(result: Value) -> ExtensionResult<Option<Self::Output>>;
}

fn typed(kind: &str, fields: Value) -> Value {
    let mut object = match fields {
        Value::Object(map) => map,
        _ => serde_json::Map::new(),
    };
    object.insert("type".to_owned(), json!(kind));
    Value::Object(object)
}

fn path(path: &std::path::Path) -> Value {
    json!(crate::utils::paths::strip_verbatim_prefix(path).to_string_lossy())
}

fn optional_path(path: &Option<PathBuf>) -> Value {
    path.as_deref().map_or(Value::Null, self::path)
}

fn messages(messages: &[AgentMessage]) -> Value {
    Value::Array(messages.iter().map(|message| (**message).clone()).collect())
}

fn compaction_reason(reason: CompactionReason) -> &'static str {
    match reason {
        CompactionReason::Manual => "manual",
        CompactionReason::Threshold => "threshold",
        CompactionReason::Overflow => "overflow",
    }
}

fn invocation(call: &ToolInvocation) -> Value {
    json!({
        "toolCallId": call.tool_call_id,
        "toolName": call.tool_name,
        "parentToolCallId": call.parent_tool_call_id,
    })
}

fn merge(base: Value, extra: Value) -> Value {
    match (base, extra) {
        (Value::Object(mut base), Value::Object(extra)) => {
            base.extend(extra);
            Value::Object(base)
        }
        (base, _) => base,
    }
}

fn decode<T: serde::de::DeserializeOwned>(value: &Value, what: &str) -> ExtensionResult<T> {
    serde_json::from_value(value.clone()).map_err(|error| format!("Invalid {what}: {error}"))
}

macro_rules! notification {
    ($event:ty, $name:literal, |$this:ident| $payload:expr) => {
        impl JsEvent for $event {
            fn payload(&self) -> Value {
                let $this = self;
                typed($name, $payload)
            }

            fn output(_result: Value) -> ExtensionResult<Option<()>> {
                Ok(None)
            }
        }
    };
}

notification!(SessionStartEvent, "session_start", |e| json!({
    "reason": match e.reason {
        SessionStartReason::Startup => "startup",
        SessionStartReason::Reload => "reload",
        SessionStartReason::New => "new",
        SessionStartReason::Resume => "resume",
        SessionStartReason::Fork => "fork",
    },
    "previousSessionFile": optional_path(&e.previous_session_file),
}));
notification!(
    SessionInfoChangedEvent,
    "session_info_changed",
    |e| json!({ "name": e.name })
);
notification!(SessionShutdownEvent, "session_shutdown", |e| json!({
    "reason": match e.reason {
        SessionShutdownReason::Quit => "quit",
        SessionShutdownReason::Reload => "reload",
        SessionShutdownReason::New => "new",
        SessionShutdownReason::Resume => "resume",
        SessionShutdownReason::Fork => "fork",
    },
    "targetSessionFile": optional_path(&e.target_session_file),
}));
notification!(SessionCompactEvent, "session_compact", |e| json!({
    "compactionEntry": &*e.compaction_entry,
    "fromExtension": e.from_extension,
    "reason": compaction_reason(e.reason),
    "willRetry": e.will_retry,
}));
notification!(
    SessionCompactFailedEvent,
    "session_compact_failed",
    |e| json!({
        "reason": compaction_reason(e.reason),
        "errorMessage": e.error_message,
        "aborted": e.aborted,
        "willRetry": e.will_retry,
        "fromExtension": e.from_extension,
    })
);
notification!(SessionTreeEvent, "session_tree", |e| json!({
    "newLeafId": e.new_leaf_id,
    "oldLeafId": e.old_leaf_id,
    "summaryEntry": e.summary_entry.as_deref(),
    "fromExtension": e.from_extension,
}));
notification!(AgentStartEvent, "agent_start", |_e| json!({}));
notification!(
    AgentEndEvent,
    "agent_end",
    |e| json!({ "messages": messages(&e.messages) })
);
notification!(
    AgentSettledEvent,
    "agent_settled",
    |e| json!({ "aborted": e.aborted })
);
notification!(TurnStartEvent, "turn_start", |e| json!({
    "turnIndex": e.turn_index,
    "timestamp": e.timestamp,
}));
notification!(
    MessageStartEvent,
    "message_start",
    |e| json!({ "message": &*e.message })
);
notification!(MessageUpdateEvent, "message_update", |e| json!({
    "message": &*e.message,
    "assistantMessageEvent": serde_json::to_value(&e.assistant_message_event).unwrap_or(Value::Null),
}));
notification!(ToolExecutionStartEvent, "tool_execution_start", |e| merge(
    invocation(&e.call),
    json!({ "args": e.args })
));
notification!(
    ToolExecutionUpdateEvent,
    "tool_execution_update",
    |e| merge(
        invocation(&e.call),
        json!({
            "args": e.args,
            "partialResult": serde_json::to_value(&e.partial_result).unwrap_or(Value::Null),
        })
    )
);
notification!(ToolExecutionEndEvent, "tool_execution_end", |e| merge(
    invocation(&e.call),
    json!({
        "result": serde_json::to_value(&e.result).unwrap_or(Value::Null),
        "isError": e.is_error,
        "durationMs": e.duration_ms,
    })
));
notification!(ModelSelectEvent, "model_select", |e| json!({
    "model": serde_json::to_value(&*e.model).unwrap_or(Value::Null),
    "previousModel": e.previous_model.as_deref().map(|m| serde_json::to_value(m).unwrap_or(Value::Null)),
    "source": match e.source {
        ModelSelectSource::Set => "set",
        ModelSelectSource::Cycle => "cycle",
        ModelSelectSource::Restore => "restore",
    },
}));
notification!(
    ThinkingLevelSelectEvent,
    "thinking_level_select",
    |e| json!({
        "level": serde_json::to_value(e.level).unwrap_or(Value::Null),
        "previousLevel": serde_json::to_value(e.previous_level).unwrap_or(Value::Null),
    })
);
notification!(
    AfterProviderResponseEvent,
    "after_provider_response",
    |e| json!({
        "status": e.status,
        "headers": &e.headers,
    })
);

notification!(ProviderStreamEvent, "provider_stream_event", |e| json!({
    "provider": &e.provider,
    "api": &e.api,
    "model": &e.model,
    "data": &e.data,
}));

fn ui_prompt(prompt: &UiPrompt) -> Value {
    json!({
        "reason": "ui_prompt",
        "kind": match prompt.kind {
            UiPromptKind::Select => "select",
            UiPromptKind::Confirm => "confirm",
            UiPromptKind::Input => "input",
            UiPromptKind::Editor => "editor",
            UiPromptKind::Custom => "custom",
        },
        "title": prompt.title,
    })
}

notification!(UiPromptStartEvent, "ui_prompt_start", |e| ui_prompt(&e.0));
notification!(UiPromptEndEvent, "ui_prompt_end", |e| ui_prompt(&e.0));

fn cancel(result: &Value) -> Option<bool> {
    result.get("cancel").and_then(Value::as_bool)
}

impl JsEvent for SessionBeforeSwitchEvent {
    fn payload(&self) -> Value {
        typed(
            "session_before_switch",
            json!({
                "reason": match self.reason {
                    SessionSwitchReason::New => "new",
                    SessionSwitchReason::Resume => "resume",
                },
                "targetSessionFile": optional_path(&self.target_session_file),
            }),
        )
    }

    fn output(result: Value) -> ExtensionResult<Option<SessionBeforeSwitchResult>> {
        Ok(Some(SessionBeforeSwitchResult {
            cancel: cancel(&result),
        }))
    }
}

impl JsEvent for SessionBeforeForkEvent {
    fn payload(&self) -> Value {
        typed(
            "session_before_fork",
            json!({
                "entryId": self.entry_id,
                "position": match self.position {
                    ForkPosition::Before => "before",
                    ForkPosition::At => "at",
                },
            }),
        )
    }

    fn output(result: Value) -> ExtensionResult<Option<SessionBeforeForkResult>> {
        Ok(Some(SessionBeforeForkResult {
            cancel: cancel(&result),
            skip_conversation_restore: result
                .get("skipConversationRestore")
                .and_then(Value::as_bool),
        }))
    }
}

fn agent_messages(result: &Value, key: &str) -> Option<Vec<AgentMessage>> {
    result
        .get(key)?
        .as_array()
        .map(|items| items.iter().cloned().map(AgentMessage::new).collect())
}

impl JsEvent for ContextEvent {
    fn payload(&self) -> Value {
        typed("context", json!({ "messages": messages(&self.messages) }))
    }

    fn output(result: Value) -> ExtensionResult<Option<ContextEventResult>> {
        Ok(Some(ContextEventResult {
            messages: agent_messages(&result, "messages"),
        }))
    }
}

impl JsEvent for MessageEndEvent {
    fn payload(&self) -> Value {
        typed("message_end", json!({ "message": &*self.message }))
    }

    fn output(result: Value) -> ExtensionResult<Option<MessageEndEventResult>> {
        Ok(Some(MessageEndEventResult {
            message: result
                .get("message")
                .filter(|message| !message.is_null())
                .cloned()
                .map(AgentMessage::new),
        }))
    }
}

impl JsEvent for BeforeProviderRequestEvent {
    fn payload(&self) -> Value {
        typed(
            "before_provider_request",
            json!({ "payload": self.payload }),
        )
    }

    fn output(result: Value) -> ExtensionResult<Option<Value>> {
        Ok(Some(result))
    }
}

fn string_map(value: Option<&Value>) -> indexmap::IndexMap<String, String> {
    value
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .filter_map(|(key, item)| Some((key.clone(), item.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn options_json(options: &crate::core::extensions::SystemPromptOptions) -> Value {
    json!({
        "customPrompt": options.custom_prompt,
        "forceSystemPrompt": options.force_system_prompt,
        "selectedTools": options.selected_tools,
        "hiddenTools": options.hidden_tools,
        "toolSnippets": options.tool_snippets,
        "toolGuidelines": options.tool_guidelines,
        "promptGuidelines": options.prompt_guidelines,
        "appendSystemPrompt": options.append_system_prompt,
        "sections": options.sections,
        "cwd": options.cwd.to_string_lossy(),
        "contextFiles": options.context_files.iter().map(|file| json!({
            "path": file.path.to_string_lossy(),
            "content": file.content,
        })).collect::<Vec<_>>(),
        "skills": options.skills,
    })
}

pub(super) fn apply_options(
    options: &mut crate::core::extensions::SystemPromptOptions,
    value: &Value,
) {
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    options.custom_prompt = text("customPrompt");
    options.force_system_prompt = text("forceSystemPrompt");
    options.selected_tools = string_list(value.get("selectedTools"));
    options.hidden_tools = string_list(value.get("hiddenTools"));
    options.tool_snippets = string_map(value.get("toolSnippets"));
    options.tool_guidelines = value
        .get("toolGuidelines")
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .map(|(key, item)| (key.clone(), string_list(Some(item))))
                .collect()
        })
        .unwrap_or_default();
    options.prompt_guidelines = string_list(value.get("promptGuidelines"));
    options.append_system_prompt = text("appendSystemPrompt").unwrap_or_default();
    options.sections = string_map(value.get("sections"));
    options.context_files = value
        .get("contextFiles")
        .and_then(Value::as_array)
        .map(|files| {
            files
                .iter()
                .filter_map(|file| {
                    Some(crate::core::extensions::ContextFile {
                        path: PathBuf::from(file.get("path")?.as_str()?),
                        content: file.get("content")?.as_str()?.to_owned(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    if let Some(skills) = value.get("skills").and_then(Value::as_array) {
        options.skills = skills.clone();
    }
}

impl JsEvent for BeforeAgentStartEvent {
    fn payload(&self) -> Value {
        let base = json!({
            "systemPrompt": self.prompt.render(),
            "systemPromptOptions": options_json(&self.prompt.options.read()),
        });
        let specific = match &self.trigger {
            BeforeAgentStartTrigger::User { prompt, images } => json!({
                "messageType": "user",
                "prompt": prompt,
                "images": images,
            }),
            BeforeAgentStartTrigger::Custom { message } => json!({
                "messageType": "custom",
                "message": &**message,
            }),
        };
        typed("before_agent_start", merge(base, specific))
    }

    fn absorb(&mut self, event: &Value) {
        if let Some(options) = event.get("systemPromptOptions") {
            apply_options(&mut self.prompt.options.write(), options);
        }
    }

    fn output(result: Value) -> ExtensionResult<Option<BeforeAgentStartEventResult>> {
        let message = match result.get("message").filter(|message| !message.is_null()) {
            Some(message) => Some(decode::<CustomMessage>(message, "custom message")?),
            None => None,
        };
        Ok(Some(BeforeAgentStartEventResult {
            message,
            system_prompt: result
                .get("systemPrompt")
                .and_then(Value::as_str)
                .map(str::to_owned),
        }))
    }
}

impl JsEvent for ToolCallEvent {
    fn payload(&self) -> Value {
        merge(
            typed("tool_call", invocation(&self.call)),
            json!({ "input": &self.input }),
        )
    }

    fn absorb(&mut self, event: &Value) {
        if let Some(input) = event.get("input").and_then(Value::as_object) {
            self.input = input.clone();
        }
    }

    fn output(result: Value) -> ExtensionResult<Option<BeforeToolCallResult>> {
        decode(&result, "tool_call result").map(Some)
    }
}

impl JsEvent for ToolResultEvent {
    fn payload(&self) -> Value {
        merge(
            typed("tool_result", invocation(&self.call)),
            json!({
                "input": &self.input,
                "content": self.result.content,
                "details": self.result.details,
                "structuredContent": self.result.structured_content,
                "isError": self.result.is_error.unwrap_or(false),
                "usage": self.result.usage,
            }),
        )
    }

    fn output(result: Value) -> ExtensionResult<Option<ToolResultEventResult>> {
        let content = match result.get("content").filter(|content| !content.is_null()) {
            Some(content) => Some(decode::<Vec<InputContent>>(content, "tool_result content")?),
            None => None,
        };
        let present = |key: &str| result.get(key).filter(|value| !value.is_null()).cloned();
        Ok(Some(ToolResultEventResult {
            content,
            details: present("details"),
            structured_content: present("structuredContent"),
            is_error: result.get("isError").and_then(Value::as_bool),
            usage: match present("usage") {
                Some(usage) => Some(decode(&usage, "tool_result usage")?),
                None => None,
            },
        }))
    }
}

impl JsEvent for InputEvent {
    fn payload(&self) -> Value {
        let mut payload = json!({
            "text": self.text,
            "source": match self.source {
                InputSource::Interactive => "interactive",
                InputSource::Rpc => "rpc",
                InputSource::Extension => "extension",
            },
        });
        if let Some(images) = self.images.as_deref() {
            payload["images"] = json!(images);
        }
        if let Some(behavior) = self.streaming_behavior {
            payload["streamingBehavior"] = json!(match behavior {
                StreamingBehavior::Steer => "steer",
                StreamingBehavior::FollowUp => "followUp",
            });
        }
        typed("input", payload)
    }

    fn output(result: Value) -> ExtensionResult<Option<InputEventResult>> {
        match result.get("action").and_then(Value::as_str) {
            Some("continue") => Ok(Some(InputEventResult::Continue)),
            Some("handled") => Ok(Some(InputEventResult::Handled)),
            Some("transform") => {
                let text = result
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or("Input transform needs a text field")?
                    .to_owned();
                let images = match result.get("images").filter(|images| !images.is_null()) {
                    Some(images) => Some(Arc::new(decode::<Vec<ImageContent>>(
                        images,
                        "input images",
                    )?)),
                    None => None,
                };
                Ok(Some(InputEventResult::Transform { text, images }))
            }
            _ => Ok(None),
        }
    }
}

impl JsEvent for ResourcesDiscoverEvent {
    fn payload(&self) -> Value {
        typed(
            "resources_discover",
            json!({
                "cwd": path(&self.cwd),
                "reason": match self.reason {
                    DiscoveryReason::Startup => "startup",
                    DiscoveryReason::Reload => "reload",
                },
            }),
        )
    }

    fn output(result: Value) -> ExtensionResult<Option<ResourcesDiscoverResult>> {
        let paths = |key: &str| -> Vec<PathBuf> {
            result
                .get(key)
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(PathBuf::from))
                        .collect()
                })
                .unwrap_or_default()
        };
        Ok(Some(ResourcesDiscoverResult {
            skill_paths: paths("skillPaths"),
            prompt_paths: paths("promptPaths"),
            theme_paths: paths("themePaths"),
        }))
    }
}

fn draft_json(draft: &SessionBoundaryDraft) -> Value {
    match draft {
        SessionBoundaryDraft::Custom { custom_type, data } => {
            json!({ "type": "custom", "customType": custom_type, "data": data })
        }
        SessionBoundaryDraft::CustomMessage(message) => merge(
            json!({ "type": "custom_message" }),
            serde_json::to_value(message).unwrap_or(Value::Null),
        ),
        SessionBoundaryDraft::ContextEdit {
            target_id,
            replacement,
        } => json!({ "type": "context_edit", "targetId": target_id, "replacement": replacement }),
        SessionBoundaryDraft::Compaction {
            summary,
            first_kept_entry_id,
            details,
            usage,
        } => json!({
            "type": "compaction",
            "summary": summary,
            "firstKeptEntryId": first_kept_entry_id,
            "details": details,
            "usage": usage,
        }),
    }
}

fn parse_draft(value: &Value) -> ExtensionResult<SessionBoundaryDraft> {
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    let present = |key: &str| value.get(key).filter(|item| !item.is_null()).cloned();
    match value.get("type").and_then(Value::as_str) {
        Some("custom") => Ok(SessionBoundaryDraft::Custom {
            custom_type: text("customType").ok_or("Boundary entry needs customType")?,
            data: present("data"),
        }),
        Some("custom_message") => Ok(SessionBoundaryDraft::CustomMessage(decode(
            value,
            "custom message entry",
        )?)),
        Some("context_edit") => Ok(SessionBoundaryDraft::ContextEdit {
            target_id: text("targetId").ok_or("Boundary entry needs targetId")?,
            replacement: value.get("replacement").cloned().unwrap_or(Value::Null),
        }),
        Some("compaction") => Ok(SessionBoundaryDraft::Compaction {
            summary: text("summary").ok_or("Boundary entry needs summary")?,
            first_kept_entry_id: text("firstKeptEntryId"),
            details: present("details"),
            usage: match present("usage") {
                Some(usage) => Some(decode(&usage, "boundary usage")?),
                None => None,
            },
        }),
        other => Err(format!("Unknown boundary entry type {other:?}")),
    }
}

fn boundary_payload(proposal: &BoundaryProposal, outcome: AgentActivityOutcome) -> Value {
    let context = &proposal.context;
    json!({
        "entries": proposal.entries.iter().map(draft_json).collect::<Vec<_>>(),
        "continue": proposal.should_continue,
        "context": {
            "contextEntries": context.context_entries.iter().map(|entry| json!({
                "sourceEntry": &*entry.source_entry,
                "messages": messages(&entry.messages),
            })).collect::<Vec<_>>(),
            "contextMessages": messages(&context.context_messages),
            "llmMessages": serde_json::to_value(&context.llm_messages).unwrap_or(Value::Null),
            "pendingMessages": messages(&context.pending_messages),
            "canContinue": context.can_continue,
        },
        "outcome": match outcome {
            AgentActivityOutcome::Completed => "completed",
            AgentActivityOutcome::Aborted => "aborted",
            AgentActivityOutcome::Error => "error",
        },
    })
}

fn boundary_output(result: Value) -> ExtensionResult<Option<BoundaryResult>> {
    let entries = match result.get("entries").filter(|entries| !entries.is_null()) {
        Some(Value::Array(items)) => Some(items.iter().map(parse_draft).collect::<Result<_, _>>()?),
        Some(_) => return Err("Boundary entries must be an array".to_owned()),
        None => None,
    };
    Ok(Some(BoundaryResult {
        entries,
        should_continue: result.get("continue").and_then(Value::as_bool),
    }))
}

impl JsEvent for TurnEndEvent {
    fn payload(&self) -> Value {
        merge(
            typed(
                "turn_end",
                json!({
                    "turnIndex": self.turn_index,
                    "message": &*self.message,
                    "toolResults": serde_json::to_value(&self.tool_results).unwrap_or(Value::Null),
                    "messageEntryId": self.message_entry_id,
                    "toolResultEntryIds": self.tool_result_entry_ids,
                }),
            ),
            boundary_payload(&self.proposal, self.outcome),
        )
    }

    fn output(result: Value) -> ExtensionResult<Option<BoundaryResult>> {
        boundary_output(result)
    }
}

impl JsEvent for AgentBeforeSettleEvent {
    fn payload(&self) -> Value {
        merge(
            typed("agent_before_settle", json!({})),
            boundary_payload(&self.proposal, self.outcome),
        )
    }

    fn output(result: Value) -> ExtensionResult<Option<BoundaryResult>> {
        boundary_output(result)
    }
}

notification!(McpServersChangeEvent, "mcp_servers_change", |e| json!({
    "servers": e.servers.iter().map(|server| json!({
        "name": server.name,
        "config": server.config,
        "extensionPath": server.extension_path.to_string_lossy(),
    })).collect::<Vec<_>>(),
}));

impl JsEvent for ContextWithSystemEvent {
    fn payload(&self) -> Value {
        typed(
            "context_with_system",
            json!({ "messages": messages(&self.messages) }),
        )
    }

    fn output(result: Value) -> ExtensionResult<Option<ContextEventResult>> {
        Ok(Some(ContextEventResult {
            messages: agent_messages(&result, "messages"),
        }))
    }
}

impl JsEvent for CacheWarmingDecisionEvent {
    fn payload(&self) -> Value {
        typed(
            "cache_warming_decision",
            json!({
                "warmCost": self.warm_cost,
                "missCost": self.miss_cost,
                "continuationProbability": self.continuation_probability,
                "action": match self.action {
                    CacheWarmingAction::Warm => "warm",
                    CacheWarmingAction::Stop => "stop",
                },
            }),
        )
    }

    fn output(result: Value) -> ExtensionResult<Option<CacheWarmingDecisionEventResult>> {
        Ok(Some(CacheWarmingDecisionEventResult {
            action: match result.get("action").and_then(Value::as_str) {
                Some("warm") => Some(CacheWarmingAction::Warm),
                Some("stop") => Some(CacheWarmingAction::Stop),
                _ => None,
            },
        }))
    }
}

impl JsEvent for BeforeProviderHeadersEvent {
    fn payload(&self) -> Value {
        typed(
            "before_provider_headers",
            json!({ "headers": &self.headers }),
        )
    }

    fn absorb(&mut self, event: &Value) {
        if let Some(headers) = event.get("headers").and_then(Value::as_object) {
            self.headers = headers
                .iter()
                .map(|(key, value)| (key.clone(), value.as_str().map(str::to_owned)))
                .collect();
        }
    }

    fn output(_result: Value) -> ExtensionResult<Option<()>> {
        Ok(None)
    }
}

fn subscribe_user_bash(shared: &Arc<ExtShared>, handler: u64) -> ExtensionResult<Subscription> {
    let owner = shared.clone();
    shared.api().on::<UserBashEvent>(move |event, ctx| {
        let owner = owner.clone();
        let ctx = ctx.clone();
        let payload = json!({
            "event": typed(
                "user_bash",
                json!({
                    "command": event.command,
                    "excludeFromContext": event.exclude_from_context,
                    "cwd": path(&event.cwd),
                }),
            ),
        });
        async move {
            let reply = owner
                .invoke(handler, Scope::of(ctx.clone()), payload)
                .await?;
            let Some(result) = reply.get("result").filter(|value| !value.is_null()) else {
                return Ok(None);
            };
            let operations = result
                .get("operations")
                .and_then(|operations| operations.get("exec"))
                .and_then(Value::as_u64)
                .map(|exec_handler| {
                    let runner = owner.clone();
                    let context = ctx.clone();
                    BashOperations {
                        exec: Arc::new(move |request: BashRequest| {
                            let runner = runner.clone();
                            let context = context.clone();
                            async move {
                                let scope = Scope {
                                    signal: request.signal.clone(),
                                    on_data: Some(request.on_data.clone()),
                                    ..Scope::of(context)
                                };
                                let reply = runner
                                    .invoke(
                                        exec_handler,
                                        scope,
                                        json!({
                                            "command": request.command,
                                            "cwd": path(&request.cwd),
                                            "hasSignal": request.signal.is_some(),
                                        }),
                                    )
                                    .await?;
                                Ok(reply
                                    .get("exitCode")
                                    .and_then(Value::as_i64)
                                    .map(|code| code as i32))
                            }
                            .boxed()
                        }),
                    }
                });
            let mut plain = result.clone();
            if operations.is_some()
                && let Some(map) = plain.as_object_mut()
            {
                map.insert("operations".to_owned(), json!({}));
            }
            UserBashEventResult::from_value(&plain, operations).map(Some)
        }
        .boxed()
    })
}

fn completion(value: &Value, what: &str) -> ExtensionResult<CompactionResult> {
    Ok(CompactionResult {
        summary: value
            .get("summary")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{what} needs a summary"))?
            .to_owned(),
        first_kept_entry_id: value
            .get("firstKeptEntryId")
            .and_then(Value::as_str)
            .map(str::to_owned),
        tokens_before: value
            .get("tokensBefore")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        details: value.get("details").filter(|v| !v.is_null()).cloned(),
        usage: match value.get("usage").filter(|v| !v.is_null()) {
            Some(usage) => Some(decode(usage, "usage")?),
            None => None,
        },
    })
}

impl JsEvent for SessionBeforeCompactEvent {
    fn payload(&self) -> Value {
        typed(
            "session_before_compact",
            json!({
                "preparation": self.preparation,
                "branchEntries": self.branch_entries.iter().map(|entry| (**entry).clone()).collect::<Vec<_>>(),
                "customInstructions": self.custom_instructions,
                "reason": compaction_reason(self.reason),
                "willRetry": self.will_retry,
            }),
        )
    }

    fn output(result: Value) -> ExtensionResult<Option<SessionBeforeCompactResult>> {
        let compaction = match result.get("compaction").filter(|v| !v.is_null()) {
            Some(value) => Some(completion(value, "compaction")?),
            None => None,
        };
        Ok(Some(SessionBeforeCompactResult {
            cancel: cancel(&result),
            compaction,
        }))
    }
}

impl JsEvent for SessionBeforeTreeEvent {
    fn payload(&self) -> Value {
        let preparation = &self.preparation;
        typed(
            "session_before_tree",
            json!({
                "preparation": {
                    "targetId": preparation.target_id,
                    "oldLeafId": preparation.old_leaf_id,
                    "commonAncestorId": preparation.common_ancestor_id,
                    "entriesToSummarize": preparation.entries_to_summarize.iter().map(|entry| (**entry).clone()).collect::<Vec<_>>(),
                    "userWantsSummary": preparation.user_wants_summary,
                    "customInstructions": preparation.custom_instructions,
                    "replaceInstructions": preparation.replace_instructions,
                    "label": preparation.label,
                },
            }),
        )
    }

    fn output(result: Value) -> ExtensionResult<Option<SessionBeforeTreeResult>> {
        let summary = match result.get("summary").filter(|v| !v.is_null()) {
            Some(value) => {
                let done = completion(value, "tree summary")?;
                Some(TreeSummary {
                    summary: done.summary,
                    details: done.details,
                    usage: done.usage,
                })
            }
            None => None,
        };
        Ok(Some(SessionBeforeTreeResult {
            cancel: cancel(&result),
            summary,
            custom_instructions: result
                .get("customInstructions")
                .and_then(Value::as_str)
                .map(str::to_owned),
            replace_instructions: result.get("replaceInstructions").and_then(Value::as_bool),
            label: result
                .get("label")
                .and_then(Value::as_str)
                .map(str::to_owned),
        }))
    }
}

fn subscribe_project_trust(shared: &Arc<ExtShared>, handler: u64) -> ExtensionResult<Subscription> {
    let owner = shared.clone();
    shared.api().on::<ProjectTrustEvent>(move |event, trust| {
        let owner = owner.clone();
        let payload = json!({
            "event": typed("project_trust", json!({
                "cwd": path(&event.cwd),
                "hasUI": trust.has_ui(),
                "mode": match trust.mode {
                    crate::core::extensions::ExtensionMode::Tui => "tui",
                    crate::core::extensions::ExtensionMode::Rpc => "rpc",
                    crate::core::extensions::ExtensionMode::Json => "json",
                    crate::core::extensions::ExtensionMode::Print => "print",
                },
            })),
        });
        let scope = Scope {
            ctx: None,
            trust: Some(trust.clone()),
            signal: None,
            on_update: None,
            caller_id: None,
            setup: None,
            on_data: None,
        };
        async move {
            let reply = owner.invoke(handler, scope, payload).await?;
            let Some(result) = reply.get("result").filter(|value| !value.is_null()) else {
                return Ok(None);
            };
            let trusted = match result.get("trusted") {
                Some(Value::String(text)) if text == "yes" => ProjectTrustDecision::Yes,
                Some(Value::String(text)) if text == "no" => ProjectTrustDecision::No,
                Some(Value::Bool(true)) => ProjectTrustDecision::Yes,
                Some(Value::Bool(false)) => ProjectTrustDecision::No,
                _ => ProjectTrustDecision::Undecided,
            };
            Ok(Some(ProjectTrustEventResult {
                trusted,
                remember: result.get("remember").and_then(Value::as_bool),
            }))
        }
        .boxed()
    })
}

fn subscribe_to<E: JsEvent>(
    shared: &Arc<ExtShared>,
    handler: u64,
) -> ExtensionResult<Subscription> {
    let owner = shared.clone();
    shared.api().on::<E>(move |event, ctx| {
        let owner = owner.clone();
        let ctx = ctx.clone();
        let payload = json!({ "event": event.payload() });
        async move {
            let reply = owner.invoke(handler, Scope::of(ctx), payload).await?;
            if let Some(after) = reply.get("event") {
                event.absorb(after);
            }
            match reply.get("result") {
                None | Some(Value::Null) => Ok(None),
                Some(result) => E::output(result.clone()),
            }
        }
        .boxed()
    })
}

pub(super) fn subscribe(
    shared: &Arc<ExtShared>,
    name: &str,
    handler: u64,
) -> ExtensionResult<Subscription> {
    match name {
        "session_start" => subscribe_to::<SessionStartEvent>(shared, handler),
        "session_info_changed" => subscribe_to::<SessionInfoChangedEvent>(shared, handler),
        "session_before_switch" => subscribe_to::<SessionBeforeSwitchEvent>(shared, handler),
        "session_before_fork" => subscribe_to::<SessionBeforeForkEvent>(shared, handler),
        "session_compact" => subscribe_to::<SessionCompactEvent>(shared, handler),
        "session_compact_failed" => subscribe_to::<SessionCompactFailedEvent>(shared, handler),
        "session_shutdown" => subscribe_to::<SessionShutdownEvent>(shared, handler),
        "session_tree" => subscribe_to::<SessionTreeEvent>(shared, handler),
        "context" => subscribe_to::<ContextEvent>(shared, handler),
        "before_provider_request" => subscribe_to::<BeforeProviderRequestEvent>(shared, handler),
        "after_provider_response" => subscribe_to::<AfterProviderResponseEvent>(shared, handler),
        "provider_stream_event" => subscribe_to::<ProviderStreamEvent>(shared, handler),
        "before_agent_start" => subscribe_to::<BeforeAgentStartEvent>(shared, handler),
        "agent_start" => subscribe_to::<AgentStartEvent>(shared, handler),
        "agent_end" => subscribe_to::<AgentEndEvent>(shared, handler),
        "agent_settled" => subscribe_to::<AgentSettledEvent>(shared, handler),
        "ui_prompt_start" => subscribe_to::<UiPromptStartEvent>(shared, handler),
        "ui_prompt_end" => subscribe_to::<UiPromptEndEvent>(shared, handler),
        "turn_start" => subscribe_to::<TurnStartEvent>(shared, handler),
        "project_trust" => subscribe_project_trust(shared, handler),
        "mcp_servers_change" => subscribe_to::<McpServersChangeEvent>(shared, handler),
        "context_with_system" => subscribe_to::<ContextWithSystemEvent>(shared, handler),
        "cache_warming_decision" => subscribe_to::<CacheWarmingDecisionEvent>(shared, handler),
        "before_provider_headers" => subscribe_to::<BeforeProviderHeadersEvent>(shared, handler),
        "user_bash" => subscribe_user_bash(shared, handler),
        "session_before_compact" => subscribe_to::<SessionBeforeCompactEvent>(shared, handler),
        "session_before_tree" => subscribe_to::<SessionBeforeTreeEvent>(shared, handler),
        "turn_end" => subscribe_to::<TurnEndEvent>(shared, handler),
        "agent_before_settle" => subscribe_to::<AgentBeforeSettleEvent>(shared, handler),
        "message_start" => subscribe_to::<MessageStartEvent>(shared, handler),
        "message_update" => subscribe_to::<MessageUpdateEvent>(shared, handler),
        "message_end" => subscribe_to::<MessageEndEvent>(shared, handler),
        "tool_execution_start" => subscribe_to::<ToolExecutionStartEvent>(shared, handler),
        "tool_execution_update" => subscribe_to::<ToolExecutionUpdateEvent>(shared, handler),
        "tool_execution_end" => subscribe_to::<ToolExecutionEndEvent>(shared, handler),
        "model_select" => subscribe_to::<ModelSelectEvent>(shared, handler),
        "thinking_level_select" => subscribe_to::<ThinkingLevelSelectEvent>(shared, handler),
        "input" => subscribe_to::<InputEvent>(shared, handler),
        "tool_call" => subscribe_to::<ToolCallEvent>(shared, handler),
        "tool_result" => subscribe_to::<ToolResultEvent>(shared, handler),
        "resources_discover" => subscribe_to::<ResourcesDiscoverEvent>(shared, handler),
        other => Err(format!(
            "The \"{other}\" event is not supported by Pixy extensions yet"
        )),
    }
}
