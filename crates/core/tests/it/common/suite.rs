use std::sync::Arc;

use parking_lot::Mutex;
use pixy_ai::{
    providers::faux::{
        FauxAssistantMessageOptions, FauxModelDefinition, FauxResponseStep, faux_assistant_message,
        faux_tool_call,
    },
    types::{AssistantMessage, StopReason},
};
use pixy_core::core::{
    agent_session::PromptOptions,
    extensions::{BoundaryResult, SessionBoundaryDraft},
};
use serde_json::{Value, json};

use crate::session_support::{BoxedToolFuture, Harness, text_result, text_tool};

pub type Seen = Arc<Mutex<Vec<String>>>;

pub fn seen() -> Seen {
    Arc::new(Mutex::new(Vec::new()))
}

pub fn reply(text: &str) -> FauxResponseStep {
    faux_assistant_message(text, FauxAssistantMessageOptions::default()).into()
}

pub fn stopped(text: &str, stop_reason: StopReason) -> FauxResponseStep {
    faux_assistant_message(
        text,
        FauxAssistantMessageOptions {
            stop_reason: Some(stop_reason),
            ..Default::default()
        },
    )
    .into()
}

pub fn failed(message: &str) -> FauxResponseStep {
    faux_assistant_message(
        "",
        FauxAssistantMessageOptions {
            stop_reason: Some(StopReason::Error),
            error_message: Some(message.to_owned()),
            ..Default::default()
        },
    )
    .into()
}

pub fn with_timestamp(text: &str, stop_reason: StopReason, timestamp: i64) -> AssistantMessage {
    faux_assistant_message(
        text,
        FauxAssistantMessageOptions {
            stop_reason: Some(stop_reason),
            timestamp: Some(timestamp),
            ..Default::default()
        },
    )
}

pub fn recording_with(
    seen: &Seen,
    build: impl Fn() -> AssistantMessage + Send + Sync + 'static,
) -> FauxResponseStep {
    let seen = seen.clone();
    FauxResponseStep::Factory(Arc::new(move |request| {
        seen.lock()
            .push(serde_json::to_string(&request.context.messages).unwrap());
        let message = build();
        Box::pin(async move { Ok(message) })
    }))
}

pub fn recording(seen: &Seen, text: &'static str) -> FauxResponseStep {
    recording_with(seen, move || {
        faux_assistant_message(text, FauxAssistantMessageOptions::default())
    })
}

pub fn model_def(id: &str, context_window: i64, max_tokens: i64) -> FauxModelDefinition {
    FauxModelDefinition {
        id: id.to_owned(),
        context_window: Some(context_window),
        max_tokens: Some(max_tokens),
        ..Default::default()
    }
}

pub fn call_count(harness: &Harness) -> usize {
    harness.faux.state().call_count
}

pub fn count_events(harness: &Harness, name: &str) -> usize {
    harness
        .event_names()
        .into_iter()
        .filter(|event| *event == name)
        .count()
}

pub fn entries(harness: &Harness) -> Vec<Value> {
    harness
        .session_manager
        .lock()
        .get_entries()
        .into_iter()
        .map(|entry| (*entry).clone())
        .collect()
}

pub fn entries_of_type(harness: &Harness, kind: &str) -> Vec<Value> {
    entries(harness)
        .into_iter()
        .filter(|entry| entry["type"] == kind)
        .collect()
}

pub fn has_custom_message(harness: &Harness, custom_type: &str) -> bool {
    entries(harness)
        .iter()
        .any(|entry| entry["type"] == "custom_message" && entry["customType"] == custom_type)
}

pub async fn prompt(harness: &Harness, text: &str) {
    harness
        .session
        .prompt(text, PromptOptions::default())
        .await
        .unwrap();
}

pub fn continue_with(entries: Vec<SessionBoundaryDraft>) -> BoundaryResult {
    BoundaryResult {
        entries: Some(entries),
        should_continue: Some(true),
    }
}

pub fn commit(entries: Vec<SessionBoundaryDraft>) -> BoundaryResult {
    BoundaryResult {
        entries: Some(entries),
        should_continue: None,
    }
}

pub fn custom(custom_type: &str, data: Value) -> SessionBoundaryDraft {
    SessionBoundaryDraft::Custom {
        custom_type: custom_type.to_owned(),
        data: Some(data),
    }
}

pub fn edit(target_id: &str, replacement: Value) -> SessionBoundaryDraft {
    SessionBoundaryDraft::ContextEdit {
        target_id: target_id.to_owned(),
        replacement,
    }
}

pub fn last_user_entry_id(branch: &[Arc<Value>]) -> String {
    branch
        .iter()
        .rev()
        .find(|entry| entry["type"] == "message" && entry["message"]["role"] == "user")
        .map(|entry| entry["id"].as_str().unwrap().to_owned())
        .expect("missing user entry")
}

pub fn message_ids_with_roles(branch: &[Arc<Value>], roles: &[&str]) -> Vec<String> {
    branch
        .iter()
        .filter(|entry| {
            entry["type"] == "message"
                && roles
                    .iter()
                    .any(|role| entry["message"]["role"] == json!(role))
        })
        .map(|entry| entry["id"].as_str().unwrap().to_owned())
        .collect()
}

pub fn message_texts(values: &[Value]) -> Vec<String> {
    values
        .iter()
        .map(|message| match &message["content"] {
            Value::String(text) => text.clone(),
            Value::Array(blocks) => blocks
                .iter()
                .filter(|block| block["type"] == "text")
                .map(|block| block["text"].as_str().unwrap_or_default())
                .collect::<Vec<_>>()
                .join("\n"),
            _ => String::new(),
        })
        .collect()
}

pub fn projected_texts(harness: &Harness) -> Vec<String> {
    let projection = harness.session_manager.lock().build_session_projection();
    let values: Vec<Value> = projection
        .messages
        .iter()
        .map(|message| (**message).clone())
        .collect();
    message_texts(&values)
}

pub fn tool_calls(calls: Vec<(&str, Value)>) -> FauxResponseStep {
    faux_assistant_message(
        calls
            .into_iter()
            .map(|(name, args)| faux_tool_call(name, args, None))
            .collect::<Vec<_>>(),
        FauxAssistantMessageOptions {
            stop_reason: Some(StopReason::ToolUse),
            ..Default::default()
        },
    )
    .into()
}

pub fn echo_tool() -> pixy_core::core::extensions::ToolDefinition {
    text_tool("echo", |args| -> BoxedToolFuture {
        let text = args["text"].as_str().unwrap_or_default().to_owned();
        Box::pin(async move { Ok(text_result(text)) })
    })
}

pub fn user_entry(harness: &Harness, text: &str) -> String {
    crate::agent_session_compaction::append_user(
        harness,
        text,
        crate::agent_session_compaction::now(),
    )
}

pub fn assistant_entry(harness: &Harness, text: &str) -> String {
    let message = with_timestamp(
        text,
        StopReason::Stop,
        crate::agent_session_compaction::now(),
    );
    crate::agent_session_compaction::append_assistant(harness, &message)
}

pub fn branch_message_roles(harness: &Harness) -> Vec<String> {
    harness
        .session_manager
        .lock()
        .get_branch(None)
        .iter()
        .filter(|entry| entry["type"] == "message")
        .map(|entry| {
            entry["message"]["role"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
        .collect()
}

pub fn leaf_id(harness: &Harness) -> Option<String> {
    harness
        .session_manager
        .lock()
        .get_leaf_id()
        .map(str::to_owned)
}

pub fn command_actions(
    runtime: &pixy_core::core::agent_session_runtime::AgentSessionRuntime,
) -> pixy_core::core::extensions::ExtensionCommandContextActions {
    use futures::future::BoxFuture;
    use pixy_core::core::{
        agent_session_runtime::RuntimeSwitchSessionOptions,
        extensions::{
            ExtensionCommandContextActions, ForkOptions, NavigateTreeOptions, NewSessionOptions,
            SessionChange, SwitchSessionOptions,
        },
    };
    let for_idle = runtime.clone();
    let for_new = runtime.clone();
    let for_fork = runtime.clone();
    let for_tree = runtime.clone();
    let for_switch = runtime.clone();
    let for_reload = runtime.clone();
    ExtensionCommandContextActions {
        wait_for_idle: Some(Arc::new(move |()| {
            let session = for_idle.session();
            Box::pin(async move { session.wait_for_idle().await })
        })),
        new_session: Some(Arc::new(move |options: Option<NewSessionOptions>| {
            let runtime = for_new.clone();
            Box::pin(async move {
                runtime
                    .new_session(options)
                    .await
                    .map_err(|e| e.to_string())
            }) as BoxFuture<'static, Result<SessionChange, String>>
        })),
        fork: Some(Arc::new(
            move |(entry_id, options): (String, Option<ForkOptions>)| {
                let runtime = for_fork.clone();
                Box::pin(async move {
                    runtime
                        .fork(&entry_id, options)
                        .await
                        .map(|result| SessionChange {
                            cancelled: result.cancelled,
                        })
                        .map_err(|e| e.to_string())
                }) as BoxFuture<'static, Result<SessionChange, String>>
            },
        )),
        navigate_tree: Some(Arc::new(
            move |(target, options): (String, Option<NavigateTreeOptions>)| {
                let session = for_tree.session();
                Box::pin(async move {
                    let options = options.unwrap_or_default();
                    session
                        .navigate_tree(
                            &target,
                            pixy_core::core::agent_session::NavigateTreeOptions {
                                summarize: options.summarize.unwrap_or(false),
                                custom_instructions: options.custom_instructions,
                                replace_instructions: options.replace_instructions,
                                label: options.label,
                            },
                        )
                        .await
                        .map(|result| SessionChange {
                            cancelled: result.cancelled,
                        })
                }) as BoxFuture<'static, Result<SessionChange, String>>
            },
        )),
        switch_session: Some(Arc::new(
            move |(path, options): (std::path::PathBuf, Option<SwitchSessionOptions>)| {
                let runtime = for_switch.clone();
                Box::pin(async move {
                    runtime
                        .switch_session(
                            &path,
                            RuntimeSwitchSessionOptions {
                                with_session: options.and_then(|options| options.with_session),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(|e| e.to_string())
                }) as BoxFuture<'static, Result<SessionChange, String>>
            },
        )),
        reload: Some(Arc::new(move |()| {
            let session = for_reload.session();
            Box::pin(async move {
                session
                    .reload(pixy_core::core::agent_session::ReloadOptions::default())
                    .await
            }) as BoxFuture<'static, Result<(), String>>
        })),
    }
}

pub async fn bind_commands(runtime: &pixy_core::core::agent_session_runtime::AgentSessionRuntime) {
    async fn rebind(runtime: &pixy_core::core::agent_session_runtime::AgentSessionRuntime) {
        runtime
            .session()
            .bind_extensions(pixy_core::core::agent_session::ExtensionBindings {
                command_context_actions: Some(command_actions(runtime)),
                ..Default::default()
            })
            .await;
    }
    rebind(runtime).await;
    let target = runtime.clone();
    runtime.set_rebind_session(Some(Arc::new(move |_session| {
        let runtime = target.clone();
        Box::pin(async move { rebind(&runtime).await })
    })));
}

pub fn abortable_tool(
    name: &str,
    started: Arc<tokio::sync::Notify>,
    reject_after_abort: bool,
) -> pixy_core::core::extensions::ToolDefinition {
    pixy_core::core::extensions::ToolDefinition::new(
        pixy_ai::types::Tool {
            name: name.to_owned(),
            description: "Blocks until aborted".to_owned(),
            parameters: json!({"type": "object", "properties": {}}),
            constrained_sampling: None,
        },
        name,
        Arc::new(
            move |(execution, _ctx): (
                pixy_agent::types::ToolExecution,
                pixy_core::core::extensions::ExtensionToolContext,
            )| {
                let started = started.clone();
                Box::pin(async move {
                    started.notify_one();
                    if let Some(signal) = execution.signal {
                        signal.cancelled().await;
                    }
                    if reject_after_abort {
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                        return Err("Operation aborted".to_owned());
                    }
                    Ok(text_result("tool aborted"))
                })
            },
        ),
    )
}
