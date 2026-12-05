use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Duration};

use futures::{FutureExt, StreamExt};
use pixy_agent::types::{AgentToolResult, ToolExecutionMode};
use pixy_ai::types::{ThinkingLevel, Tool};
use pixy_ext_host::BridgeReply;
use pixy_identity as identity;
use serde_json::{Value, json};

use crate::core::extensions::{
    ArgumentCompletions, AutocompleteItem, CommandHandler, CommandOptions, CompactOptions,
    CustomMessage, DialogOptions, ExecOptions, ExtensionCommandContext, ExtensionMode, FlagType,
    FlagValue, MessageContent, MessageDelivery, NotificationLevel, SendMessageOptions,
    SendUserMessageOptions, StreamingBehavior, ToolAnnotations, ToolDefinition, ToolExposure,
    UiRequest, UiResponse, UiUpdate, WidgetContent, WidgetPlacement,
};

use super::{ExtShared, Scope, events, host_io, register};

type Reply = Result<Value, String>;

pub(super) fn bootstrap() -> String {
    let source = include_str!("api.js");
    let names = json!({
        "displayName": identity::APP_DISPLAY_NAME,
        "onUsage": identity::EXTENSION_ON_USAGE,
        "registerCommandUsage": identity::EXTENSION_REGISTER_COMMAND_USAGE,
        "tags": identity::EXTENSION_BRIDGE_TAGS.iter().copied().collect::<BTreeMap<_, _>>(),
    });
    format!("((host, global) => {source}(host, global, {names}))")
}

const REPLAYED: [&str; 18] = [
    identity::EXTENSION_BRIDGE_ON,
    identity::EXTENSION_BRIDGE_EVENTS_ON,
    identity::EXTENSION_BRIDGE_REGISTER_TOOL,
    identity::EXTENSION_BRIDGE_REGISTER_COMMAND,
    identity::EXTENSION_BRIDGE_REGISTER_SHORTCUT,
    identity::EXTENSION_BRIDGE_REGISTER_FLAG,
    identity::EXTENSION_BRIDGE_REGISTER_PROVIDER,
    identity::EXTENSION_BRIDGE_REGISTER_MCP_SERVER,
    identity::EXTENSION_BRIDGE_REGISTER_VIRTUAL_MODEL,
    identity::EXTENSION_BRIDGE_REGISTER_MESSAGE_RENDERER,
    identity::EXTENSION_BRIDGE_REGISTER_ENTRY_RENDERER,
    identity::EXTENSION_BRIDGE_REGISTER_MARKDOWN_TRANSFORMER,
    identity::EXTENSION_BRIDGE_REGISTER_TOOL_RENDERER,
    identity::EXTENSION_BRIDGE_REGISTER_COMPONENT_HOST,
    identity::EXTENSION_BRIDGE_OFF,
    identity::EXTENSION_BRIDGE_UNREGISTER_PROVIDER,
    identity::EXTENSION_BRIDGE_UNREGISTER_MCP_SERVER,
    identity::EXTENSION_BRIDGE_UNREGISTER_VIRTUAL_MODEL,
];

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn required_text(value: &Value, key: &str) -> Result<String, String> {
    text(value, key).ok_or_else(|| format!("Missing string field \"{key}\""))
}

fn handler_id(value: &Value, key: &str) -> Option<u64> {
    value.get(key).and_then(Value::as_u64)
}

fn decode<T: serde::de::DeserializeOwned>(value: Value, what: &str) -> Result<T, String> {
    serde_json::from_value(value).map_err(|error| format!("Invalid {what}: {error}"))
}

fn encode<T: serde::Serialize>(value: &T) -> Reply {
    serde_json::to_value(value).map_err(|error| error.to_string())
}

fn ready(reply: Reply) -> BridgeReply {
    BridgeReply::Ready(reply)
}

fn pending(future: impl Future<Output = Reply> + Send + 'static) -> BridgeReply {
    BridgeReply::Pending(future.boxed())
}

pub(super) fn model_runtime(
    context: &crate::core::extensions::ExtensionContext,
) -> Result<Arc<parking_lot::Mutex<crate::core::model_runtime::ModelRuntime>>, String> {
    let runner = crate::core::extensions::ExtensionRunner::upgrade(&context.inner)?;
    let state = runner.inner.state.lock();
    state.check_active()?;
    state
        .core
        .as_ref()
        .and_then(|core| core.model_runtime.clone())
        .ok_or_else(|| "Extension model registry is not bound".to_owned())
}

fn timeout_of(value: &Value) -> Option<Duration> {
    value
        .get("timeout")
        .and_then(Value::as_f64)
        .filter(|millis| *millis > 0.0)
        .map(|millis| Duration::from_millis(millis as u64))
}

pub(super) fn replay(shared: &Arc<ExtShared>, name: &str, arg: Value) -> Reply {
    extension_call(shared, name, arg)
}

pub(super) fn dispatch(shared: &Arc<ExtShared>, name: &str, scope: u64, arg: Value) -> BridgeReply {
    if let Some(reply) = register::dispatch(shared, name, scope, &arg) {
        return reply;
    }
    if let Some(reply) = host_io::dispatch(shared, name, &arg) {
        return reply;
    }
    match name {
        identity::EXTENSION_BRIDGE_EXEC => exec(shared, arg),
        "ui.select" | "ui.confirm" | "ui.input" | "ui.editor" => {
            ui_prompt(shared, name, scope, arg)
        }
        "ctx.newSession" | "ctx.fork" | "ctx.navigateTree" | "ctx.switchSession" | "ctx.reload" => {
            session_operation(shared, name, scope, arg)
        }
        identity::EXTENSION_BRIDGE_SET_MODEL => {
            let shared = shared.clone();
            pending(async move {
                let model: pixy_ai::types::Model = decode(arg, "model")?;
                let changed = shared.api().set_model(Arc::new(model)).await?;
                Ok(Value::Bool(changed))
            })
        }
        "ctx.executeTool" => execute_tool(shared, scope, arg),
        "signal.wait" => {
            let token = signal_of(shared, scope, &arg);
            pending(async move {
                match token {
                    Some(token) => token.cancelled().await,
                    None => futures::future::pending::<()>().await,
                }
                Ok(Value::Null)
            })
        }
        "ctx.waitForIdle" => match shared.context(scope) {
            Ok(ctx) => pending(async move {
                ExtensionCommandContext { session: ctx }
                    .wait_for_idle()
                    .await?;
                Ok(Value::Null)
            }),
            Err(error) => ready(Err(error)),
        },
        _ => ready(call(shared, name, scope, arg)),
    }
}

fn exec(shared: &Arc<ExtShared>, arg: Value) -> BridgeReply {
    let shared = shared.clone();
    pending(async move {
        let command = required_text(&arg, "command")?;
        let args = arg
            .get("args")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| item.as_str().unwrap_or_default().to_owned())
                    .collect()
            })
            .unwrap_or_default();
        let signal = arg.get("signal").and_then(|reference| {
            let scope = reference.get("scope")?.as_u64()?;
            signal_of(&shared, scope, reference.get("source")?)
        });
        let options = ExecOptions {
            cwd: text(&arg, "cwd").map(|cwd| {
                PathBuf::from(crate::utils::paths::plugin_path_text(&cwd, cfg!(windows)))
            }),
            timeout: timeout_of(&arg),
            max_buffer: arg
                .get("maxBuffer")
                .and_then(Value::as_u64)
                .map(|bytes| bytes as usize),
            signal,
        };
        let api = shared.api();
        let result = if api.has_exec_action() {
            api.exec(command, args, options).await?
        } else {
            crate::core::exec::exec_command(
                &shared.environment(),
                crate::core::extensions::ExecRequest {
                    command,
                    args,
                    options,
                },
            )
            .await?
        };
        Ok(json!({
            "stdout": result.stdout,
            "stderr": result.stderr,
            "code": result.code,
            "killed": result.killed,
            "truncated": result.truncated,
        }))
    })
}

fn ui_prompt(shared: &Arc<ExtShared>, name: &str, scope: u64, arg: Value) -> BridgeReply {
    let ui = match shared.ui(scope) {
        Ok(ui) => ui,
        Err(error) => return ready(Err(error)),
    };
    let dialog = DialogOptions {
        timeout: timeout_of(&arg),
        signal: None,
    };
    let title = text(&arg, "title").unwrap_or_default();
    let request = match name {
        "ui.select" => UiRequest::Select {
            title,
            options: arg
                .get("options")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .map(|item| item.as_str().unwrap_or_default().to_owned())
                        .collect()
                })
                .unwrap_or_default(),
            dialog,
        },
        "ui.confirm" => UiRequest::Confirm {
            title,
            message: text(&arg, "message").unwrap_or_default(),
            dialog,
        },
        "ui.input" => UiRequest::Input {
            title,
            placeholder: text(&arg, "placeholder"),
            dialog,
        },
        _ => UiRequest::Editor {
            title,
            prefill: text(&arg, "prefill"),
        },
    };
    pending(async move {
        Ok(match ui.prompt(request).await? {
            UiResponse::Text(text) => Value::String(text),
            UiResponse::Confirmed(confirmed) => Value::Bool(confirmed),
            UiResponse::None | UiResponse::Custom(_) => Value::Null,
        })
    })
}

fn call(shared: &Arc<ExtShared>, name: &str, scope: u64, arg: Value) -> Reply {
    if name.starts_with(identity::EXTENSION_BRIDGE_PREFIX) {
        let kept = REPLAYED.contains(&name).then(|| arg.clone());
        let reply = extension_call(shared, name, arg);
        if let (Ok(value), Some(arg)) = (&reply, kept) {
            shared.record(name, arg, value.as_u64());
        }
        return reply;
    }
    if let Some(rest) = name.strip_prefix("ui.") {
        return ui_call(shared, rest, scope, arg);
    }
    if let Some(rest) = name.strip_prefix("setup.") {
        return setup_call(shared, rest, scope, arg);
    }
    if let Some(rest) = name.strip_prefix("session.") {
        return session_call(shared, rest, scope, arg);
    }
    if let Some(rest) = name.strip_prefix("ctx.") {
        return ctx_call(shared, rest, scope, arg);
    }
    match name {
        "console" => Ok(Value::Null),
        "app.version" => Ok(Value::String(
            shared.environment().app_config().version().to_owned(),
        )),
        "app.configDirName" => Ok(Value::String(
            shared
                .environment()
                .app_config()
                .config_dir_name()
                .to_owned(),
        )),
        "exec.maxBuffer" => Ok(Value::from(crate::core::exec::MAX_STRING_LENGTH as u64)),
        "app.agentDir" => crate::config::get_agent_dir(&shared.environment())
            .map(|dir| Value::String(dir.to_string_lossy().into_owned()))
            .map_err(|error| error.to_string()),
        "signal.present" => Ok(Value::Bool(signal_of(shared, scope, &arg).is_some())),
        "signal.aborted" => Ok(Value::Bool(
            signal_of(shared, scope, &arg).is_some_and(|signal| signal.is_cancelled()),
        )),
        "bash.data" => {
            let bytes: Vec<u8> = match arg.get("bytes").and_then(Value::as_array) {
                Some(items) => items
                    .iter()
                    .map(|item| item.as_u64().unwrap_or(0) as u8)
                    .collect(),
                None => text(&arg, "text").unwrap_or_default().into_bytes(),
            };
            if let Some(Some(on_data)) = shared.with_scope(scope, |entry| entry.on_data.clone()) {
                on_data(&bytes);
            }
            Ok(Value::Null)
        }
        "tool.update" => {
            let partial: AgentToolResult = decode(arg, "tool update")?;
            if let Some(Some(on_update)) = shared.with_scope(scope, |scope| scope.on_update.clone())
            {
                on_update(partial);
            }
            Ok(Value::Null)
        }
        other => register::call(shared, other, scope, arg)
            .unwrap_or_else(|| Err(format!("Unknown host call \"{other}\""))),
    }
}

pub(super) fn signal_of(
    shared: &Arc<ExtShared>,
    scope: u64,
    source: &Value,
) -> Option<tokio_util::sync::CancellationToken> {
    if source.as_str() == Some("tool") {
        return shared
            .with_scope(scope, |scope| scope.signal.clone())
            .flatten();
    }
    shared.context(scope).ok()?.signal().ok().flatten()
}

fn extension_call(shared: &Arc<ExtShared>, name: &str, arg: Value) -> Reply {
    let api = &shared.api();
    match name {
        identity::EXTENSION_BRIDGE_ON => {
            let event = required_text(&arg, "event")?;
            let handler = handler_id(&arg, "handler").ok_or("Missing handler")?;
            let subscription = events::subscribe(shared, &event, handler)?;
            Ok(json!(shared.keep(subscription)))
        }
        identity::EXTENSION_BRIDGE_REPORT_ERROR => {
            let runner = shared.api().runner()?;
            runner.report(
                shared.api().path(),
                &required_text(&arg, "event")?,
                text(&arg, "error").unwrap_or_default(),
            );
            Ok(Value::Null)
        }
        identity::EXTENSION_BRIDGE_OFF => {
            if let Some(id) = arg.as_u64() {
                shared.release(id);
            }
            Ok(Value::Null)
        }
        identity::EXTENSION_BRIDGE_EVENTS_EMIT => {
            let channel = required_text(&arg, "channel")?;
            let data = arg.get("data").cloned().unwrap_or(Value::Null);
            let api = shared.api();
            let delivery = api.emit_event_deferred(&channel, data, api.path())?;
            (shared.spawn)(delivery);
            Ok(Value::Null)
        }
        identity::EXTENSION_BRIDGE_EVENTS_ON => {
            let channel = required_text(&arg, "channel")?;
            let handler = handler_id(&arg, "handler").ok_or("Missing handler")?;
            let owner = shared.clone();
            let subscription = api.on_event(channel, move |data: Arc<Value>| {
                let queued = owner.api().context().and_then(|ctx| {
                    owner.invoke_queued(handler, Scope::of(ctx), json!({ "data": &*data }))
                });
                match queued {
                    Ok(future) => async move { future.await.map(|_| ()) }.boxed(),
                    Err(error) => futures::future::ready(Err(error)).boxed(),
                }
            })?;
            Ok(json!(shared.keep(subscription)))
        }
        identity::EXTENSION_BRIDGE_REGISTER_TOOL => register_tool(shared, arg),
        identity::EXTENSION_BRIDGE_REGISTER_COMMAND => register_command(shared, arg),
        identity::EXTENSION_BRIDGE_REGISTER_SHORTCUT => {
            let shortcut = required_text(&arg, "shortcut")?;
            let handler = handler_id(&arg, "handler").ok_or("Missing handler")?;
            let owner = shared.clone();
            api.register_shortcut(
                shortcut,
                text(&arg, "description"),
                Arc::new(move |ctx| {
                    let owner = owner.clone();
                    async move {
                        owner
                            .invoke(handler, Scope::of(ctx), Value::Null)
                            .await
                            .map(|_| ())
                    }
                    .boxed()
                }),
            )?;
            Ok(Value::Null)
        }
        identity::EXTENSION_BRIDGE_REGISTER_FLAG => {
            let name = required_text(&arg, "name")?;
            let kind = match arg.get("type").and_then(Value::as_str) {
                Some("boolean") => FlagType::Boolean,
                Some("string") => FlagType::String,
                _ => {
                    return Err(format!(
                        "Flag \"{name}\" must have type \"boolean\" or \"string\""
                    ));
                }
            };
            let default = match arg.get("default") {
                None | Some(Value::Null) => None,
                Some(Value::Bool(value)) => Some(FlagValue::Boolean(*value)),
                Some(Value::String(value)) => Some(FlagValue::String(value.clone())),
                Some(other) => {
                    return Err(format!(
                        "Invalid default for flag \"{name}\": expected {}, got {}",
                        kind.name(),
                        json_type(other)
                    ));
                }
            };
            api.register_flag(name, kind, text(&arg, "description"), default)?;
            Ok(Value::Null)
        }
        identity::EXTENSION_BRIDGE_GET_FLAG => {
            Ok(match api.get_flag(arg.as_str().unwrap_or_default())? {
                Some(FlagValue::Boolean(value)) => Value::Bool(value),
                Some(FlagValue::String(value)) => Value::String(value),
                None => Value::Null,
            })
        }
        identity::EXTENSION_BRIDGE_SEND_MESSAGE => {
            let message: CustomMessage = decode(
                arg.get("message").cloned().unwrap_or(Value::Null),
                "custom message",
            )?;
            let options = arg.get("options").cloned().unwrap_or(Value::Null);
            api.send_message(
                message,
                SendMessageOptions {
                    trigger_turn: options.get("triggerTurn").and_then(Value::as_bool),
                    deliver_as: match options.get("deliverAs").and_then(Value::as_str) {
                        Some("steer") => Some(MessageDelivery::Steer),
                        Some("followUp") => Some(MessageDelivery::FollowUp),
                        Some("nextTurn") => Some(MessageDelivery::NextTurn),
                        _ => None,
                    },
                },
            )?;
            Ok(Value::Null)
        }
        identity::EXTENSION_BRIDGE_SEND_USER_MESSAGE => {
            let content: MessageContent = decode(
                arg.get("content").cloned().unwrap_or(Value::Null),
                "user message content",
            )?;
            let options = arg.get("options").cloned().unwrap_or(Value::Null);
            api.send_user_message(
                content,
                SendUserMessageOptions {
                    deliver_as: match options.get("deliverAs").and_then(Value::as_str) {
                        Some("steer") => Some(StreamingBehavior::Steer),
                        Some("followUp") => Some(StreamingBehavior::FollowUp),
                        _ => None,
                    },
                    expand_prompt_templates: options
                        .get("expandPromptTemplates")
                        .and_then(Value::as_bool),
                },
            )?;
            Ok(Value::Null)
        }
        identity::EXTENSION_BRIDGE_APPEND_ENTRY => {
            let data = match arg.get("data") {
                None | Some(Value::Null) => None,
                Some(value) => Some(value.clone()),
            };
            api.append_entry(required_text(&arg, "customType")?, data)?;
            Ok(Value::Null)
        }
        identity::EXTENSION_BRIDGE_APPEND_USAGE => {
            if !arg.is_object() || !arg["usage"].is_object() || !arg["usage"]["cost"].is_object() {
                return Err(
                    "Invalid usage record: expected record, usage, and cost objects".into(),
                );
            }
            api.append_usage(decode(arg, "usage record")?)?;
            Ok(Value::Null)
        }
        identity::EXTENSION_BRIDGE_SET_SESSION_NAME => {
            api.set_session_name(arg.as_str().unwrap_or_default())?;
            Ok(Value::Null)
        }
        identity::EXTENSION_BRIDGE_GET_SESSION_NAME => {
            Ok(api.get_session_name()?.map_or(Value::Null, Value::String))
        }
        identity::EXTENSION_BRIDGE_SET_LABEL => {
            api.set_label(required_text(&arg, "entryId")?, text(&arg, "label"))?;
            Ok(Value::Null)
        }
        identity::EXTENSION_BRIDGE_GET_ACTIVE_TOOLS => encode(&api.get_active_tools()?),
        identity::EXTENSION_BRIDGE_GET_ALL_TOOLS => Ok(Value::Array(
            api.get_all_tools()?
                .iter()
                .map(|tool| {
                    json!({
                        "name": tool.definition.name(),
                        "description": tool.definition.declaration.description,
                        "parameters": tool.definition.declaration.parameters,
                        "sourceInfo": { "path": tool.extension_path.to_string_lossy() },
                    })
                })
                .collect(),
        )),
        identity::EXTENSION_BRIDGE_GET_SETTINGS => Ok(Value::Object(api.get_settings()?)),
        identity::EXTENSION_BRIDGE_SET_ACTIVE_TOOLS => {
            api.set_active_tools(decode(arg, "tool names")?)?;
            Ok(Value::Null)
        }
        identity::EXTENSION_BRIDGE_GET_COMMANDS => Ok(Value::Array(
            api.get_commands()?
                .into_iter()
                .map(|command| {
                    json!({
                        "name": command.name,
                        "description": command.description,
                        "source": command.source,
                        "sourceInfo": { "source": command.source },
                    })
                })
                .collect(),
        )),
        identity::EXTENSION_BRIDGE_GET_THINKING_LEVEL => match api.get_thinking_level()? {
            Some(level) => encode(&level),
            None => Ok(Value::Null),
        },
        identity::EXTENSION_BRIDGE_SET_THINKING_LEVEL => {
            let level: ThinkingLevel = decode(arg, "thinking level")?;
            api.set_thinking_level(level)?;
            Ok(Value::Null)
        }
        other => register::extension_call(shared, other, arg)
            .unwrap_or_else(|| Err(format!("Unknown host call \"{other}\""))),
    }
}

fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "object",
        Value::Object(_) => "object",
    }
}

fn register_tool(shared: &Arc<ExtShared>, arg: Value) -> Reply {
    let name = required_text(&arg, "name")?;
    let execute_id = handler_id(&arg, "execute").ok_or("Missing execute handler")?;
    let declaration = Tool {
        name: name.clone(),
        description: text(&arg, "description").unwrap_or_default(),
        parameters: arg.get("parameters").cloned().unwrap_or(Value::Null),
        constrained_sampling: None,
    };
    let owner = shared.clone();
    let tool_name = name.clone();
    let mut definition = ToolDefinition::new(
        declaration,
        text(&arg, "label").unwrap_or_else(|| name.clone()),
        Arc::new(move |(execution, ctx)| {
            let owner = owner.clone();
            let tool_name = tool_name.clone();
            async move {
                let payload = json!({
                    "toolCallId": execution.tool_call_id,
                    "params": execution.args,
                    "hasSignal": execution.signal.is_some(),
                });
                let scope = Scope {
                    ctx: Some(ctx.session.clone()),
                    trust: None,
                    signal: execution.signal.clone(),
                    on_update: Some(execution.on_update.clone()),
                    caller_id: Some(execution.tool_call_id.clone()),
                    setup: None,
                    on_data: None,
                };
                let value = owner.invoke(execute_id, scope, payload).await?;
                serde_json::from_value::<AgentToolResult>(value)
                    .map_err(|error| format!("Invalid result from tool \"{tool_name}\": {error}"))
            }
            .boxed()
        }),
    );
    let options = &mut definition.options;
    options.renderers = register::tool_renderers(shared, &arg);
    options.prompt_snippet = text(&arg, "promptSnippet");
    if let Some(items) = arg.get("promptGuidelines").and_then(Value::as_array) {
        options.prompt_guidelines = items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect();
    }
    options.output_schema = arg.get("outputSchema").filter(|v| !v.is_null()).cloned();
    options.default_active = arg.get("defaultActive").and_then(Value::as_bool);
    options.execution_mode = match arg.get("executionMode").and_then(Value::as_str) {
        Some("sequential") => Some(ToolExecutionMode::Sequential),
        Some("parallel") => Some(ToolExecutionMode::Parallel),
        _ => None,
    };
    options.exposure = match arg.get("exposure").and_then(Value::as_str) {
        None | Some("direct") => ToolExposure::Direct,
        Some("model-only") => ToolExposure::ModelOnly,
        Some("codemode") => ToolExposure::Codemode,
        Some("deferred") => ToolExposure::Deferred,
        Some("hidden") => ToolExposure::Hidden,
        Some(other) => return Err(format!("Tool \"{name}\" has unknown exposure \"{other}\"")),
    };
    if let Some(annotations) = arg.get("annotations").filter(|value| value.is_object()) {
        let flag = |key: &str| annotations.get(key).and_then(Value::as_bool);
        options.annotations = Some(ToolAnnotations {
            read_only_hint: flag("readOnlyHint"),
            destructive_hint: flag("destructiveHint"),
            idempotent_hint: flag("idempotentHint"),
            open_world_hint: flag("openWorldHint"),
        });
    }
    if let Some(prepare_id) = handler_id(&arg, "prepareArguments") {
        let owner = shared.clone();
        options.prepare_arguments = Some(Arc::new(move |args| {
            let ctx = owner
                .api()
                .context()
                .map_err(pixy_ai::types::StreamError::new)?;
            owner
                .invoke_blocking(prepare_id, Scope::of(ctx), json!({ "args": args }))
                .map_err(pixy_ai::types::StreamError::new)
        }));
    }
    shared.api().register_tool(definition)?;
    Ok(Value::Null)
}

fn register_command(shared: &Arc<ExtShared>, arg: Value) -> Reply {
    let name = required_text(&arg, "name")?;
    let handler_ref = handler_id(&arg, "handler").ok_or("Missing handler")?;
    let owner = shared.clone();
    let handler: CommandHandler = Arc::new(move |(args, command)| {
        let owner = owner.clone();
        async move {
            owner
                .invoke(
                    handler_ref,
                    Scope::of(command.session.clone()),
                    json!({ "args": args }),
                )
                .await
                .map(|_| ())
        }
        .boxed()
    });
    let completions: Option<ArgumentCompletions> = handler_id(&arg, "completions").map(|id| {
        let owner = shared.clone();
        let completions: ArgumentCompletions = Arc::new(move |prefix: String| {
            let owner = owner.clone();
            async move {
                let ctx = owner.api().context().ok()?;
                let value = owner
                    .invoke(id, Scope::of(ctx), json!({ "prefix": prefix }))
                    .await
                    .ok()?;
                let items = value.as_array()?;
                Some(
                    items
                        .iter()
                        .filter_map(|item| {
                            Some(AutocompleteItem {
                                value: item.get("value")?.as_str()?.to_owned(),
                                label: item.get("label")?.as_str()?.to_owned(),
                                description: text(item, "description"),
                            })
                        })
                        .collect(),
                )
            }
            .boxed()
        });
        completions
    });
    shared.api().register_command(
        name,
        CommandOptions {
            description: text(&arg, "description"),
            get_argument_completions: completions,
            handler,
        },
    )?;
    Ok(Value::Null)
}

fn ui_call(shared: &Arc<ExtShared>, name: &str, scope: u64, arg: Value) -> Reply {
    let ui = shared.ui(scope)?;
    match name {
        "notify" => {
            let level = match arg.get("type").and_then(Value::as_str) {
                Some("warning") => Some(NotificationLevel::Warning),
                Some("error") => Some(NotificationLevel::Error),
                Some("info") => Some(NotificationLevel::Info),
                _ => None,
            };
            ui.notify(&text(&arg, "message").unwrap_or_default(), level);
        }
        "setStatus" => ui.update(UiUpdate::Status {
            key: required_text(&arg, "key")?,
            text: text(&arg, "text"),
        }),
        "setWorkingMessage" => ui.update(UiUpdate::WorkingMessage(arg.as_str().map(str::to_owned))),
        "setWorkingVisible" => ui.update(UiUpdate::WorkingVisible(arg.as_bool().unwrap_or(true))),
        "setHiddenThinkingLabel" => {
            ui.update(UiUpdate::HiddenThinkingLabel(
                arg.as_str().map(str::to_owned),
            ));
        }
        "setWidget" => {
            let lines = arg
                .get("lines")
                .and_then(Value::as_array)
                .map(|lines| {
                    WidgetContent::Lines(
                        lines
                            .iter()
                            .map(|line| line.as_str().unwrap_or_default().to_owned())
                            .collect(),
                    )
                })
                .or_else(|| register::widget_component(shared, &arg).map(WidgetContent::Component));
            let placement = match arg.get("placement").and_then(Value::as_str) {
                Some("belowEditor") => Some(WidgetPlacement::BelowEditor),
                Some("aboveEditor") => Some(WidgetPlacement::AboveEditor),
                _ => None,
            };
            ui.update(UiUpdate::Widget {
                key: required_text(&arg, "key")?,
                content: lines,
                placement,
            });
        }
        "setTitle" => ui.update(UiUpdate::Title(arg.as_str().unwrap_or_default().to_owned())),
        "pasteToEditor" => ui.update(UiUpdate::PasteToEditor(
            arg.as_str().unwrap_or_default().to_owned(),
        )),
        "setEditorText" => ui.update(UiUpdate::EditorText(
            arg.as_str().unwrap_or_default().to_owned(),
        )),
        "getEditorText" => return Ok(Value::String(ui.editor_text())),
        other => {
            return register::ui_call(shared, &ui, other, &arg)
                .unwrap_or_else(|| Err(format!("Unknown host call \"ui.{other}\"")));
        }
    }
    Ok(Value::Null)
}

fn session_call(shared: &Arc<ExtShared>, name: &str, scope: u64, arg: Value) -> Reply {
    let ctx = shared.context(scope)?;
    let entry_json =
        |entry: Option<&Arc<Value>>| entry.map_or(Value::Null, |entry| (**entry).clone());
    let id = arg.as_str().unwrap_or_default().to_owned();
    ctx.with_session_manager(|sm| match name {
        "entries" => Ok(Value::Array(
            sm.get_entries()
                .iter()
                .map(|entry| (**entry).clone())
                .collect(),
        )),
        "branch" => Ok(Value::Array(
            sm.get_branch(arg.as_str())
                .iter()
                .map(|entry| (**entry).clone())
                .collect(),
        )),
        "leafId" => Ok(sm.get_leaf_id().map_or(Value::Null, |id| json!(id))),
        "leafEntry" => Ok(entry_json(sm.get_leaf_entry())),
        "entry" => Ok(entry_json(sm.get_entry(&id))),
        "label" => Ok(sm.get_label(&id).map_or(Value::Null, |label| json!(label))),
        "children" => Ok(Value::Array(
            sm.get_children(&id)
                .iter()
                .map(|entry| (**entry).clone())
                .collect(),
        )),
        "file" => Ok(sm
            .get_session_file()
            .map_or(Value::Null, |path| json!(path.to_string_lossy()))),
        "id" => Ok(json!(sm.get_session_id())),
        "name" => Ok(sm.get_session_name().map_or(Value::Null, Value::String)),
        "dir" => Ok(json!(sm.get_session_dir().to_string_lossy())),
        "cwd" => Ok(json!(
            crate::utils::paths::strip_verbatim_prefix(sm.get_cwd()).to_string_lossy()
        )),
        "header" => Ok(entry_json(sm.get_header())),
        "persisted" => Ok(json!(sm.is_persisted())),
        other => Err(format!("Unknown host call \"session.{other}\"")),
    })?
}

fn ctx_call(shared: &Arc<ExtShared>, name: &str, scope: u64, arg: Value) -> Reply {
    let ctx = shared.context(scope)?;
    match name {
        "mode" => Ok(json!(match ctx.mode()? {
            ExtensionMode::Tui => "tui",
            ExtensionMode::Rpc => "rpc",
            ExtensionMode::Json => "json",
            ExtensionMode::Print => "print",
        })),
        "hasUI" => Ok(json!(ctx.has_ui()?)),
        "cwd" => Ok(json!(
            crate::utils::paths::strip_verbatim_prefix(&ctx.cwd()?).to_string_lossy()
        )),
        "model" => match ctx.model()? {
            Some(model) => encode(&*model),
            None => Ok(Value::Null),
        },
        "thinkingLevel" => match ctx.thinking_level()? {
            Some(level) => encode(&level),
            None => Ok(Value::Null),
        },
        "isIdle" => Ok(json!(ctx.is_idle()?)),
        "isProjectTrusted" => Ok(json!(ctx.is_project_trusted()?)),
        "abort" => ctx.abort().map(|()| Value::Null),
        "hasPendingMessages" => Ok(json!(ctx.has_pending_messages()?)),
        "shutdown" => ctx.shutdown().map(|()| Value::Null),
        "contextUsage" => Ok(match ctx.get_context_usage()? {
            Some(usage) => json!({
                "tokens": usage.tokens,
                "contextWindow": usage.context_window,
                "percent": usage.percent,
            }),
            None => Value::Null,
        }),
        "systemPrompt" => Ok(json!(ctx.get_system_prompt()?)),
        "systemPromptOptions" => {
            let options = ExtensionCommandContext {
                session: ctx.clone(),
            }
            .get_system_prompt_options()?;
            Ok(events::options_json(&options))
        }
        "setSystemPromptOptions" => {
            let mut options = ExtensionCommandContext {
                session: ctx.clone(),
            }
            .get_system_prompt_options()?;
            events::apply_options(&mut options, &arg);
            ExtensionCommandContext {
                session: ctx.clone(),
            }
            .set_system_prompt_options(options)?;
            Ok(Value::Null)
        }
        "scopedModels" => Ok(Value::Array(
            ctx.scoped_models()?
                .iter()
                .map(|scoped| {
                    json!({
                        "model": serde_json::to_value(&*scoped.model).unwrap_or(Value::Null),
                        "thinkingLevel": scoped.thinking_level,
                    })
                })
                .collect(),
        )),
        "tools" => tools_json(shared, scope),
        "sendMessage" => {
            let message: CustomMessage = decode(
                arg.get("message").cloned().unwrap_or(Value::Null),
                "custom message",
            )?;
            let options = arg.get("options").cloned().unwrap_or(Value::Null);
            ExtensionCommandContext { session: ctx }
                .send_message(
                    message,
                    SendMessageOptions {
                        trigger_turn: options.get("triggerTurn").and_then(Value::as_bool),
                        deliver_as: match options.get("deliverAs").and_then(Value::as_str) {
                            Some("steer") => Some(MessageDelivery::Steer),
                            Some("followUp") => Some(MessageDelivery::FollowUp),
                            Some("nextTurn") => Some(MessageDelivery::NextTurn),
                            _ => None,
                        },
                    },
                )
                .map(|()| Value::Null)
        }
        "sendUserMessage" => {
            let content: MessageContent = decode(
                arg.get("content").cloned().unwrap_or(Value::Null),
                "user message content",
            )?;
            let options = arg.get("options").cloned().unwrap_or(Value::Null);
            ExtensionCommandContext { session: ctx }
                .send_user_message(
                    content,
                    SendUserMessageOptions {
                        deliver_as: match options.get("deliverAs").and_then(Value::as_str) {
                            Some("steer") => Some(StreamingBehavior::Steer),
                            Some("followUp") => Some(StreamingBehavior::FollowUp),
                            _ => None,
                        },
                        expand_prompt_templates: options
                            .get("expandPromptTemplates")
                            .and_then(Value::as_bool),
                    },
                )
                .map(|()| Value::Null)
        }
        "compact" => {
            let mut options = CompactOptions {
                custom_instructions: text(&arg, "customInstructions"),
                ..CompactOptions::default()
            };
            if let Some(id) = handler_id(&arg, "onComplete") {
                let owner = shared.clone();
                options.on_complete = Some(Arc::new(move |result| {
                    owner.spawn_invoke(
                        id,
                        json!({
                            "summary": result.summary,
                            "firstKeptEntryId": result.first_kept_entry_id,
                            "tokensBefore": result.tokens_before,
                            "details": result.details,
                        }),
                    );
                }));
            }
            if let Some(id) = handler_id(&arg, "onError") {
                let owner = shared.clone();
                options.on_error = Some(Arc::new(move |message: String| {
                    owner.spawn_invoke(id, Value::String(message));
                }));
            }
            ctx.compact(options).map(|()| Value::Null)
        }
        other => Err(format!("Unknown host call \"ctx.{other}\"")),
    }
}

fn replaced_session(
    shared: &Arc<ExtShared>,
    handler: Option<u64>,
) -> Option<crate::core::extensions::WithSession> {
    let id = handler?;
    let owner = shared.clone();
    Some(Arc::new(
        move |ctx: crate::core::extensions::ReplacedSessionContext| {
            let owner = owner.clone();
            async move {
                owner
                    .invoke(id, Scope::of(ctx.session.clone()), Value::Null)
                    .await
                    .map(|_| ())
            }
            .boxed()
        },
    ))
}

fn session_operation(shared: &Arc<ExtShared>, name: &str, scope: u64, arg: Value) -> BridgeReply {
    let ctx = match shared.context(scope) {
        Ok(ctx) => ctx,
        Err(error) => return ready(Err(error)),
    };
    let command = ExtensionCommandContext { session: ctx };
    let with_session = replaced_session(shared, handler_id(&arg, "withSession"));
    let shared_for_setup = shared.clone();
    let name = name.to_owned();
    pending(async move {
        let change = match name.as_str() {
            "ctx.newSession" => {
                command
                    .new_session(Some(crate::core::extensions::NewSessionOptions {
                        parent_session: text(&arg, "parentSession").map(PathBuf::from),
                        setup: setup_session(shared_for_setup, handler_id(&arg, "setup")),
                        with_session,
                    }))
                    .await?
            }
            "ctx.fork" => {
                let position = match arg.get("position").and_then(Value::as_str) {
                    Some("before") => Some(crate::core::extensions::ForkPosition::Before),
                    Some("at") => Some(crate::core::extensions::ForkPosition::At),
                    _ => None,
                };
                command
                    .fork(
                        required_text(&arg, "entryId")?,
                        Some(crate::core::extensions::ForkOptions {
                            position,
                            with_session,
                        }),
                    )
                    .await?
            }
            "ctx.navigateTree" => {
                command
                    .navigate_tree(
                        required_text(&arg, "targetId")?,
                        Some(crate::core::extensions::NavigateTreeOptions {
                            summarize: arg.get("summarize").and_then(Value::as_bool),
                            custom_instructions: text(&arg, "customInstructions"),
                            replace_instructions: arg
                                .get("replaceInstructions")
                                .and_then(Value::as_bool),
                            label: text(&arg, "label"),
                        }),
                    )
                    .await?
            }
            "ctx.switchSession" => {
                command
                    .switch_session(
                        PathBuf::from(required_text(&arg, "sessionPath")?),
                        Some(crate::core::extensions::SwitchSessionOptions { with_session }),
                    )
                    .await?
            }
            _ => {
                command.reload().await?;
                return Ok(Value::Null);
            }
        };
        Ok(json!({ "cancelled": change.cancelled }))
    })
}

fn execute_tool(shared: &Arc<ExtShared>, scope: u64, arg: Value) -> BridgeReply {
    let tool_ctx = shared
        .with_scope(scope, |entry| {
            entry
                .ctx
                .clone()
                .map(|session| crate::core::extensions::ExtensionToolContext {
                    session,
                    caller_id: entry.caller_id.clone().unwrap_or_default(),
                    signal: entry.signal.clone(),
                })
        })
        .flatten();
    let Some(tool_ctx) = tool_ctx else {
        return ready(Err(
            "ctx.executeTool is only available inside a tool execute()".to_owned(),
        ));
    };
    let update_handler = handler_id(&arg, "onUpdate");
    let (sender, mut receiver) = futures::channel::mpsc::unbounded::<Value>();
    let slot = Arc::new(parking_lot::Mutex::new(Some(sender)));
    let on_update: Option<pixy_agent::types::AgentToolUpdateCallback> = update_handler.map(|_| {
        let slot = slot.clone();
        let callback: pixy_agent::types::AgentToolUpdateCallback = Arc::new(move |partial| {
            if let Some(sender) = slot.lock().as_ref() {
                let _ =
                    sender.unbounded_send(serde_json::to_value(&partial).unwrap_or(Value::Null));
            }
        });
        callback
    });
    let owner = shared.clone();
    pending(async move {
        let session = tool_ctx.session.clone();
        let forward = async {
            if let Some(id) = update_handler {
                while let Some(partial) = receiver.next().await {
                    owner
                        .invoke(id, Scope::of(session.clone()), partial)
                        .await?;
                }
            }
            Ok::<(), String>(())
        };
        let run = async {
            let outcome = tool_ctx
                .execute_tool(
                    required_text(&arg, "name")?,
                    arg.get("args").cloned().unwrap_or(Value::Null),
                    crate::core::extensions::ExecuteToolOptions {
                        signal: None,
                        on_update,
                    },
                )
                .await;
            slot.lock().take();
            outcome
        };
        let (outcome, forwarded) = futures::future::join(run, forward).await;
        forwarded?;
        let outcome = outcome?;
        Ok(json!({
            "toolCall": serde_json::to_value(&outcome.tool_call).unwrap_or(Value::Null),
            "result": serde_json::to_value(&outcome.result).unwrap_or(Value::Null),
            "isError": outcome.is_error,
            "durationMs": outcome.duration_ms,
        }))
    })
}

pub(super) fn tools_json(shared: &Arc<ExtShared>, scope: u64) -> Reply {
    let ctx = shared.context(scope)?;
    let tools = crate::core::extensions::ExtensionToolContext {
        session: ctx,
        caller_id: String::new(),
        signal: None,
    }
    .tools()?;
    Ok(Value::Array(
        tools
            .iter()
            .map(|tool| serde_json::to_value(&**tool).unwrap_or(Value::Null))
            .collect(),
    ))
}

fn setup_session(
    shared: Arc<ExtShared>,
    handler: Option<u64>,
) -> Option<crate::core::extensions::SetupSession> {
    let id = handler?;
    Some(Arc::new(move |manager| {
        let owner = shared.clone();
        async move {
            let scope = Scope {
                ctx: None,
                trust: None,
                signal: None,
                on_update: None,
                caller_id: None,
                setup: Some(manager),
                on_data: None,
            };
            owner.invoke(id, scope, Value::Null).await.map(|_| ())
        }
        .boxed()
    }))
}

fn setup_call(shared: &Arc<ExtShared>, name: &str, scope: u64, arg: Value) -> Reply {
    let manager = shared
        .with_scope(scope, |entry| entry.setup.clone())
        .flatten()
        .ok_or("The session setup manager is only available inside newSession({ setup })")?;
    let mut manager = manager.lock();
    let id = match name {
        "appendMessage" => manager.append_message(crate::core::messages::AgentMessage::new(arg)),
        "appendCustomEntry" => manager.append_custom_entry(
            &required_text(&arg, "customType")?,
            arg.get("data").filter(|data| !data.is_null()).cloned(),
        ),
        "appendSessionInfo" => manager.append_session_info(arg.as_str().unwrap_or_default()),
        "appendLabelChange" => manager.append_label_change(
            &required_text(&arg, "targetId")?,
            text(&arg, "label").as_deref(),
        ),
        "entries" => {
            return Ok(Value::Array(
                manager
                    .get_entries()
                    .iter()
                    .map(|entry| (**entry).clone())
                    .collect(),
            ));
        }
        other => return Err(format!("Unknown host call \"setup.{other}\"")),
    };
    id.map(Value::String).map_err(|error| error.to_string())
}
