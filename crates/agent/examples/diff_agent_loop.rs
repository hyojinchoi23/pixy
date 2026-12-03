use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex, MutexGuard},
};

use pixy_agent::*;
use pixy_ai::{
    types::{
        AssistantMessage, AssistantMessageEvent, Model, SharedAssistantMessage,
        SimpleStreamOptions, StopReason, StreamError, Tool,
    },
    utils::{
        event_stream::EventSender,
        identity::{ClientIdentity, UserAgentMode, UserAgentName},
    },
};
use regex::Regex;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::sync::oneshot;

const TIMESTAMP: i64 = 1_700_000_000_000;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Scenario {
    name: String,
    model: Arc<Model>,
    context: ContextInput,
    #[serde(default)]
    prompts: Vec<AgentMessage>,
    #[serde(default, rename = "continue")]
    continuation: bool,
    #[serde(default)]
    config: serde_json::Map<String, Value>,
    streams: Vec<Script>,
    #[serde(default)]
    tool_actions: HashMap<String, ToolAction>,
    #[serde(default)]
    hooks: BTreeMap<String, Value>,
    abort_after_event: Option<usize>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContextInput {
    system_prompt: Option<String>,
    messages: Option<Vec<AgentMessage>>,
    tools: Option<Vec<ToolInput>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolInput {
    #[serde(flatten)]
    declaration: Tool,
    label: String,
    output_schema: Option<Value>,
    replay: Option<ToolReplay>,
    execution_mode: Option<ToolExecutionMode>,
}

impl ContextInput {
    fn build(self, fallback: Option<AgentContext>, execute: &ToolExecute) -> AgentContext {
        let fallback = fallback.unwrap_or_default();
        let mut messages = self.messages.unwrap_or(fallback.messages);
        if let Some(prompt) = self.system_prompt {
            messages.insert(
                0,
                decode(json!({"role": "system", "content": prompt, "timestamp": TIMESTAMP})),
            );
        }
        let tools = self
            .tools
            .map(|tools| {
                tools
                    .into_iter()
                    .map(|input| {
                        let mut tool =
                            AgentTool::new(input.declaration, input.label, execute.clone());
                        tool.output_schema = input.output_schema;
                        tool.replay = input.replay;
                        tool.execution_mode = input.execution_mode;
                        Arc::new(tool)
                    })
                    .collect()
            })
            .or(fallback.tools);
        AgentContext { messages, tools }
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Script {
    events: Vec<Value>,
    #[serde(rename = "final")]
    final_fields: Value,
    #[serde(default)]
    on_abort: Value,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolAction {
    result: Option<AgentToolResult>,
    error: Option<String>,
    #[serde(default)]
    updates: Vec<AgentToolResult>,
    #[serde(default)]
    late_updates: Vec<AgentToolResult>,
    #[serde(default = "last")]
    completion_order: f64,
}

fn last() -> f64 {
    9_007_199_254_740_991.0
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn decode<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).expect("valid scenario value")
}

#[derive(Default)]
struct Trace {
    entries: Vec<Value>,
    calls: HashMap<&'static str, usize>,
    problems: Vec<String>,
    events: usize,
}

type SharedTrace = Arc<Mutex<Trace>>;

fn record(trace: &SharedTrace, name: &'static str, args: impl Serialize) -> usize {
    let mut trace = lock(trace);
    trace
        .entries
        .push(json!({ "kind": "hook", "name": name, "args": args }));
    let count = trace.calls.entry(name).or_default();
    *count += 1;
    *count
}

fn signal_json(signal: Option<CancellationToken>) -> Value {
    signal.map_or(
        Value::Null,
        |signal| json!({"aborted": signal.is_cancelled()}),
    )
}

fn assistant(model: &Model, fields: &Value) -> AssistantMessage {
    let mut value = json!({
        "content": [], "api": model.api, "provider": model.provider, "model": model.id,
        "usage": pixy_ai::types::Usage::default(), "stopReason": "stop", "timestamp": TIMESTAMP,
    });
    merge(&mut value, fields);
    decode(value)
}

fn merge(target: &mut Value, fields: &Value) {
    if let (Some(target), Some(fields)) = (target.as_object_mut(), fields.as_object()) {
        target.extend(fields.clone());
    }
}

async fn play_script(
    sender: EventSender,
    model: Arc<Model>,
    script: Script,
    signal: Option<CancellationToken>,
) {
    let mut latest = None::<SharedAssistantMessage>;
    let finish_abort = |sender: EventSender, latest: Option<SharedAssistantMessage>| {
        let mut value = json!({
            "content": latest.map_or_else(Vec::new, |message| message.read(|message| message.content.clone())),
            "errorMessage": "Request was aborted",
        });
        merge(&mut value, &script.on_abort);
        value["stopReason"] = json!("aborted");
        let error = SharedAssistantMessage::new(assistant(&model, &value));
        sender.finish(
            AssistantMessageEvent::Error {
                error: error.clone(),
                reason: StopReason::Aborted,
            },
            error,
        );
    };
    let done = SharedAssistantMessage::new(assistant(&model, &script.final_fields));
    for entry in script.events {
        tokio::task::yield_now().await;
        if signal.as_ref().is_some_and(CancellationToken::is_cancelled) {
            finish_abort(sender, latest);
            return;
        }
        let kind = entry["type"].as_str().expect("script event type");
        if kind == "done" || kind == "error" {
            let reason = decode(entry["reason"].clone());
            let terminal = if kind == "done" {
                AssistantMessageEvent::Done {
                    reason,
                    message: done.clone(),
                }
            } else {
                AssistantMessageEvent::Error {
                    reason,
                    error: done.clone(),
                }
            };
            sender.finish(terminal, done);
            return;
        }
        let partial = SharedAssistantMessage::new(assistant(&model, &entry["partial"]));
        let index = || decode(entry["contentIndex"].clone());
        let field = |name: &str| decode::<String>(entry[name].clone());
        let event = match kind {
            "start" => AssistantMessageEvent::Start {
                partial: partial.clone(),
            },
            "text_start" => AssistantMessageEvent::TextStart {
                content_index: index(),
                partial: partial.clone(),
            },
            "text_delta" => AssistantMessageEvent::TextDelta {
                content_index: index(),
                delta: field("delta"),
                partial: partial.clone(),
            },
            "text_end" => AssistantMessageEvent::TextEnd {
                content_index: index(),
                content: field("content"),
                partial: partial.clone(),
            },
            "thinking_start" => AssistantMessageEvent::ThinkingStart {
                content_index: index(),
                partial: partial.clone(),
            },
            "thinking_delta" => AssistantMessageEvent::ThinkingDelta {
                content_index: index(),
                delta: field("delta"),
                partial: partial.clone(),
            },
            "thinking_end" => AssistantMessageEvent::ThinkingEnd {
                content_index: index(),
                content: field("content"),
                partial: partial.clone(),
            },
            "toolcall_start" => AssistantMessageEvent::ToolCallStart {
                content_index: index(),
                partial: partial.clone(),
            },
            "toolcall_delta" => AssistantMessageEvent::ToolCallDelta {
                content_index: index(),
                delta: field("delta"),
                partial: partial.clone(),
            },
            "toolcall_end" => AssistantMessageEvent::ToolCallEnd {
                content_index: index(),
                tool_call: decode(entry["toolCall"].clone()),
                partial: partial.clone(),
            },
            _ => panic!("Unknown scripted event: {kind}"),
        };
        latest = Some(partial);
        sender.push(event);
    }
    tokio::task::yield_now().await;
    if signal.as_ref().is_some_and(CancellationToken::is_cancelled) {
        finish_abort(sender, latest);
    } else {
        sender.end(done);
    }
}

#[derive(Default)]
struct Completions {
    waiting: Vec<Ticket>,
    active: Option<(String, Box<dyn FnOnce() + Send>)>,
}

struct Ticket {
    id: String,
    order: f64,
    release: oneshot::Sender<()>,
    settled: Box<dyn FnOnce() + Send>,
}

fn schedule(completions: &Arc<Mutex<Completions>>) {
    let completions = completions.clone();
    tokio::spawn(async move {
        tokio::task::yield_now().await;
        let mut state = lock(&completions);
        if state.active.is_none() && !state.waiting.is_empty() {
            state.waiting.sort_by(|a, b| a.order.total_cmp(&b.order));
            let ticket = state.waiting.remove(0);
            state.active = Some((ticket.id, ticket.settled));
            let _ = ticket.release.send(());
        }
    });
}

fn scenario_execute(
    actions: HashMap<String, ToolAction>,
    trace: SharedTrace,
    completions: Arc<Mutex<Completions>>,
) -> ToolExecute {
    let actions = Arc::new(actions);
    Arc::new(move |input| {
        let action = actions.get(&input.tool_call_id).cloned();
        let trace = trace.clone();
        let completions = completions.clone();
        Box::pin(async move {
            let Some(action) = action else {
                let message = format!("No tool action for {}", input.tool_call_id);
                lock(&trace).problems.push(message.clone());
                return Err(StreamError::new(message));
            };
            for update in action.updates {
                (input.on_update)(update);
            }
            let (release, wait) = oneshot::channel();
            let late_updates = action.late_updates;
            let settled = Box::new(move || {
                for update in late_updates {
                    (input.on_update)(update);
                }
            });
            lock(&completions).waiting.push(Ticket {
                id: input.tool_call_id,
                order: action.completion_order,
                release,
                settled,
            });
            schedule(&completions);
            wait.await
                .map_err(|error| StreamError::new(error.to_string()))?;
            match action.error {
                Some(error) => Err(StreamError::new(error)),
                None => Ok(action.result.expect("tool action returns a result")),
            }
        })
    })
}

fn queue_hook(name: &'static str, table: Value, trace: SharedTrace) -> PollMessages {
    Arc::new(move |()| {
        let call = record(&trace, name, [(); 0]);
        let entry = table[call.to_string()].clone();
        Box::pin(async move {
            Ok(if entry.is_null() {
                Vec::new()
            } else {
                decode(entry)
            })
        })
    })
}

fn hooks(
    input: BTreeMap<String, Value>,
    trace: &SharedTrace,
    execute: &ToolExecute,
) -> AgentLoopHooks {
    let mut hooks = AgentLoopHooks::default();
    let log = trace.clone();
    hooks.convert_to_llm = Some(Arc::new(move |messages| {
        record(&log, "convertToLlm", (&messages,));
        Box::pin(async move { Ok(default_convert_to_llm(messages)) })
    }));
    for (name, table) in input {
        let log = trace.clone();
        match name.as_str() {
            "beforeToolCall" => {
                hooks.tool_calls.before_tool_call = Some(Arc::new(move |context, signal| {
                    record(&log, "beforeToolCall", (&*context, signal_json(signal)));
                    let mut entry = table[&context.tool_call.id]
                        .as_object()
                        .cloned()
                        .unwrap_or_default();
                    if let Some(changes) = entry.shift_remove("args") {
                        merge(&mut context.args, &changes);
                    }
                    Box::pin(async move { Ok(Some(decode(Value::Object(entry)))) })
                }))
            }
            "afterToolCall" => {
                hooks.tool_calls.after_tool_call = Some(Arc::new(move |(context, signal)| {
                    record(&log, "afterToolCall", (&context, signal_json(signal)));
                    let result = decode(table[&context.call.tool_call.id].clone());
                    Box::pin(async move { Ok(result) })
                }))
            }
            "transformContext" => {
                hooks.transform_context = Some(Arc::new(move |(messages, signal)| {
                    record(&log, "transformContext", (&messages, signal_json(signal)));
                    let len = messages.len() as i64;
                    let index = |name: &str, default| {
                        let index = table[name].as_i64().unwrap_or(default);
                        (if index < 0 {
                            len.saturating_add(index)
                        } else {
                            index
                        })
                        .clamp(0, len) as usize
                    };
                    let start = index("start", 0);
                    let end = index("end", len).max(start);
                    Box::pin(async move {
                        Ok(messages.into_iter().skip(start).take(end - start).collect())
                    })
                }))
            }
            "finishTurn" => {
                hooks.finish_turn = Some(Arc::new(move |(turn, signal)| {
                    let call = record(&log, "finishTurn", (&turn, signal_json(signal)));
                    let decision = decode(table[call.to_string()].clone());
                    Box::pin(async move { Ok(decision) })
                }))
            }
            "prepareNextTurn" => {
                let execute = execute.clone();
                hooks.prepare_next_turn = Some(Arc::new(move |(turn, _)| {
                    let call = record(&log, "prepareNextTurn", (&turn,));
                    let entry = &table[call.to_string()];
                    let update = (!entry.is_null()).then(|| AgentLoopTurnUpdate {
                        context: decode::<Option<ContextInput>>(entry["context"].clone())
                            .map(|context| context.build(Some(turn.context), &execute)),
                        messages: decode::<Option<Vec<AgentMessage>>>(entry["messages"].clone())
                            .unwrap_or_default(),
                        model: decode(entry["model"].clone()),
                        thinking_level: decode(entry["thinkingLevel"].clone()),
                    });
                    Box::pin(async move { Ok(update) })
                }));
            }
            "getSteeringMessages" => {
                hooks.get_steering_messages = Some(queue_hook("getSteeringMessages", table, log))
            }
            "getFollowUpMessages" => {
                hooks.get_follow_up_messages = Some(queue_hook("getFollowUpMessages", table, log))
            }
            _ => panic!("Unknown hook: {name}"),
        }
    }
    hooks
}

fn request_identity(identity: &ClientIdentity, input: Option<&Value>) -> Value {
    let mut value = serde_json::Map::new();
    if let Some(mode) = &identity.user_agent {
        let mode = match mode {
            UserAgentMode::Named(UserAgentName::Short) => json!("short"),
            UserAgentMode::Named(UserAgentName::Detailed) => json!("detailed"),
            UserAgentMode::Custom { custom } => json!({"custom": custom}),
        };
        value.insert("userAgent".into(), mode);
    }
    if let Some(attribution) = &identity.attribution {
        let mut fields = json!({"name": attribution.name, "url": attribution.url});
        if !attribution.categories.is_empty()
            || input.is_some_and(|input| input["attribution"].get("categories").is_some())
        {
            fields["categories"] = json!(attribution.categories);
        }
        value.insert("attribution".into(), fields);
    } else if input.is_some_and(|input| input.get("attribution").is_some_and(Value::is_null)) {
        value.insert("attribution".into(), Value::Null);
    }
    if let Some(version) = &identity.version {
        value.insert("version".into(), json!(version));
    }
    Value::Object(value)
}

async fn run_scenario(scenario: Scenario) -> Result<Value, StreamError> {
    let trace = SharedTrace::default();
    let controller = CancellationToken::new();
    let completions = Arc::new(Mutex::new(Completions::default()));
    let execute = scenario_execute(scenario.tool_actions, trace.clone(), completions.clone());
    let context = scenario.context.build(None, &execute);
    let mut config = AgentLoopConfig::new(scenario.model);
    let options = Value::Object(scenario.config.clone());
    config.options = decode::<SimpleStreamOptions>(options.clone());
    config.tool_execution =
        decode::<Option<ToolExecutionMode>>(options["toolExecution"].clone()).unwrap_or_default();
    config.disable_attribution = options["identity"]
        .as_object()
        .is_some_and(|identity| identity.get("attribution").is_some_and(Value::is_null));
    config.hooks = hooks(scenario.hooks, &trace, &execute);

    let calls = Arc::new(Mutex::new(0));
    let script_count = scenario.streams.len();
    let stream: StreamFn = {
        let calls = calls.clone();
        let trace = trace.clone();
        Arc::new(move |model, context, options| {
            let mut serialized = scenario.config.clone();
            serialized.shift_remove("signal");
            serialized.insert("model".into(), json!(&model));
            match options.reasoning {
                Some(reasoning) => {
                    serialized.insert("reasoning".into(), json!(reasoning));
                }
                None => {
                    serialized.shift_remove("reasoning");
                }
            }
            if let Some(api_key) = &options.stream.api_key {
                serialized.insert("apiKey".into(), json!(api_key));
            }
            let identity = request_identity(&options.stream.identity, serialized.get("identity"));
            serialized.insert("identity".into(), identity);
            lock(&trace).entries.push(json!({ "kind": "stream", "model": model, "context": context, "options": serialized }));
            let mut calls = lock(&calls);
            let script = scenario.streams.get(*calls).cloned();
            *calls += 1;
            let script = script.unwrap_or_else(|| {
                let issue = format!("No stream script for call {calls}");
                lock(&trace).problems.push(issue.clone());
                Script {
                    events: vec![json!({"type": "error", "reason": "error"})],
                    final_fields: json!({"stopReason": "error", "errorMessage": issue}),
                    on_abort: Value::Null,
                }
            });
            let (sender, stream) = pixy_ai::types::AssistantMessageEventStream::channel();
            tokio::spawn(play_script(sender, model, script, options.stream.signal));
            Box::pin(async { Ok(stream) })
        })
    };
    let emit: AgentEventSink = {
        let trace = trace.clone();
        let signal = controller.clone();
        Arc::new(move |event| {
            let mut trace = lock(&trace);
            trace.entries.push(json!({"kind": "event", "event": event}));
            trace.events += 1;
            if Some(trace.events) == scenario.abort_after_event {
                signal.cancel();
            }
            if let AgentEvent::ToolExecutionEnd { tool_call_id, .. } = event {
                let settled = {
                    let mut state = lock(&completions);
                    if state
                        .active
                        .as_ref()
                        .is_some_and(|(id, _)| *id == tool_call_id)
                    {
                        state.active.take().map(|(_, settled)| settled)
                    } else {
                        None
                    }
                };
                if let Some(settled) = settled {
                    settled();
                    schedule(&completions);
                }
            }
            Box::pin(async { Ok(()) })
        })
    };

    let result = if scenario.continuation {
        run_agent_loop_continue(
            context,
            config,
            emit,
            Some(controller.clone()),
            Some(stream),
        )
        .await
    } else {
        run_agent_loop(
            scenario.prompts,
            context,
            config,
            emit,
            Some(controller.clone()),
            Some(stream),
        )
        .await
    };

    let mut trace = lock(&trace);
    let calls = *lock(&calls);
    if calls < script_count {
        trace
            .problems
            .push(format!("Used {calls} of {script_count} stream scripts"));
    }
    if let Some(index) = scenario.abort_after_event
        && !controller.is_cancelled()
    {
        trace
            .problems
            .push(format!("Abort event {index} was not reached"));
    }
    if !trace.problems.is_empty() {
        return Err(StreamError::new(format!(
            "{}: {}",
            scenario.name,
            trace.problems.join(", ")
        )));
    }
    let (messages, error) = match result {
        Ok(messages) => (Some(messages), None),
        Err(error) => (None, Some(error)),
    };
    Ok(json!({"trace": trace.entries, "messages": messages, "error": error}))
}

fn normalize(run: &mut Value) -> Result<(), regex::Error> {
    let uuid = Regex::new(r"(?i)^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$")?;
    let time = Regex::new(
        r"^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\.[0-9]+)?(Z|[+-][0-9]{2}:[0-9]{2})$",
    )?;
    fn walk(
        value: &mut Value,
        key: &str,
        uuid: &Regex,
        time: &Regex,
        ids: &mut HashMap<String, usize>,
    ) {
        match value {
            Value::Array(values) => {
                for value in values {
                    walk(value, "", uuid, time, ids);
                }
            }
            Value::Object(values) => {
                for (key, value) in values {
                    walk(value, key, uuid, time, ids);
                }
            }
            Value::Number(number)
                if key == "timestamp" && number.as_f64().is_some_and(|value| value > 1e9) =>
            {
                *value = json!("<EPOCH>")
            }
            Value::Number(_) if matches!(key, "durationMs" | "duration_ms" | "elapsedMs") => {
                *value = json!("<DUR>")
            }
            Value::String(string) if uuid.is_match(string) => {
                let next = ids.len() + 1;
                let id = ids.entry(string.clone()).or_insert(next);
                *string = format!("id#{id}");
            }
            Value::String(string) if time.is_match(string) => *string = "<TIME>".into(),
            _ => {}
        }
    }
    walk(run, "", &uuid, &time, &mut HashMap::new());
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let path = args
        .next()
        .filter(|_| args.next().is_none())
        .ok_or("Expected one scenario JSON path")?;
    let scenario = serde_json::from_slice(&std::fs::read(path)?)?;
    let mut result = run_scenario(scenario).await?;
    normalize(&mut result)?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}
