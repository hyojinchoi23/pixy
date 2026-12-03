use std::{
    collections::HashMap,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
};

use futures::{Stream, StreamExt, stream::FuturesUnordered};
use pixy_ai::{
    types::{
        AssistantContent, AssistantMessage, AssistantMessageEvent, Content, InputContent, Message,
        StopReason, StreamError, SystemMessage, TextContent, Tool, ToolReference,
        ToolResultMessage, TranscriptContext,
    },
    utils::{event_stream::now_ms, identity::ClientAttribution},
};
use serde_json::{Map, Value};
use tokio::{
    sync::{mpsc, watch},
    time::Instant,
};

use crate::types::*;

pub type AgentEventSink = AsyncCallback<AgentEvent, Result<(), StreamError>>;
pub type ToolUpdateSink = AsyncCallback<AgentToolResult, Result<(), StreamError>>;
type RunResult = Result<Vec<AgentMessage>, StreamError>;

pub const DEFAULT_AGENT_IDENTITY: (&str, &str, &[&str]) = ("pi", "https://pi.dev", &["cli-agent"]);

pub struct AgentEventStream {
    events: mpsc::UnboundedReceiver<AgentEvent>,
    result: watch::Receiver<Option<RunResult>>,
}

impl AgentEventStream {
    pub async fn result(&self) -> RunResult {
        let mut result = self.result.clone();
        let missing = || StreamError::new("Agent event stream ended without a result");
        result
            .wait_for(Option::is_some)
            .await
            .map_err(|_| missing())?
            .clone()
            .ok_or_else(missing)?
    }
}

impl Stream for AgentEventStream {
    type Item = AgentEvent;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<AgentEvent>> {
        self.events.poll_recv(cx)
    }
}

pub fn agent_loop(
    prompts: Vec<AgentMessage>,
    context: AgentContext,
    config: AgentLoopConfig,
    signal: Option<CancellationToken>,
    stream_fn: Option<StreamFn>,
) -> AgentEventStream {
    spawn_loop(Some(prompts), context, config, signal, stream_fn)
}

pub fn agent_loop_continue(
    context: AgentContext,
    config: AgentLoopConfig,
    signal: Option<CancellationToken>,
    stream_fn: Option<StreamFn>,
) -> Result<AgentEventStream, StreamError> {
    validate_continuation(&context)?;
    Ok(spawn_loop(None, context, config, signal, stream_fn))
}

fn spawn_loop(
    prompts: Option<Vec<AgentMessage>>,
    context: AgentContext,
    config: AgentLoopConfig,
    signal: Option<CancellationToken>,
    stream_fn: Option<StreamFn>,
) -> AgentEventStream {
    let (tx, events) = mpsc::unbounded_channel();
    let (done, result) = watch::channel(None);
    let emit: AgentEventSink = Arc::new(move |event| {
        let _ = tx.send(event);
        Box::pin(async { Ok(()) })
    });
    tokio::spawn(async move {
        done.send_replace(Some(
            run(prompts, context, config, emit, signal, stream_fn).await,
        ));
    });
    AgentEventStream { events, result }
}

pub async fn run_agent_loop(
    prompts: Vec<AgentMessage>,
    context: AgentContext,
    config: AgentLoopConfig,
    emit: AgentEventSink,
    signal: Option<CancellationToken>,
    stream_fn: Option<StreamFn>,
) -> RunResult {
    run(Some(prompts), context, config, emit, signal, stream_fn).await
}

pub async fn run_agent_loop_continue(
    context: AgentContext,
    config: AgentLoopConfig,
    emit: AgentEventSink,
    signal: Option<CancellationToken>,
    stream_fn: Option<StreamFn>,
) -> RunResult {
    validate_continuation(&context)?;
    run(None, context, config, emit, signal, stream_fn).await
}

pub(crate) fn validate_continuation(context: &AgentContext) -> Result<(), StreamError> {
    match context.messages.last() {
        None => Err(StreamError::new("Cannot continue: no messages in context")),
        Some(message) if message.is_assistant() => Err(StreamError::new(
            "Cannot continue from message role: assistant",
        )),
        Some(_) => Ok(()),
    }
}

async fn run(
    prompts: Option<Vec<AgentMessage>>,
    mut context: AgentContext,
    config: AgentLoopConfig,
    emit: AgentEventSink,
    signal: Option<CancellationToken>,
    stream_fn: Option<StreamFn>,
) -> RunResult {
    let new_messages = prompts
        .map(|prompts| declare_tool_changes(&context, prompts))
        .unwrap_or_default();
    context.messages.extend(new_messages.iter().cloned());
    emit(AgentEvent::AgentStart).await?;
    emit(AgentEvent::TurnStart).await?;
    for message in &new_messages {
        emit_message(&emit, message.clone()).await?;
    }
    let stream_fn = match stream_fn {
        Some(stream_fn) => stream_fn,
        None => config.default_stream_fn.get_default_stream_fn()?,
    };
    AgentLoop {
        context,
        new_messages,
        config,
        signal,
        emit,
        stream_fn,
    }
    .run()
    .await
}

struct AgentLoop {
    context: AgentContext,
    new_messages: Vec<AgentMessage>,
    config: AgentLoopConfig,
    signal: Option<CancellationToken>,
    emit: AgentEventSink,
    stream_fn: StreamFn,
}

impl AgentLoop {
    async fn run(mut self) -> RunResult {
        let mut last_turn = None;
        let mut pending = poll(&self.config.hooks.get_steering_messages).await?;
        loop {
            let mut prepared = Vec::new();
            if let Some((message, results)) = last_turn.take() {
                if let Some(hook) = &self.config.hooks.prepare_next_turn
                    && let Some(update) =
                        hook((self.turn(message, results), self.signal.clone())).await?
                {
                    self.update_request(update.context, update.model, update.thinking_level);
                    prepared = update.messages;
                }
                if pending.is_empty() {
                    pending = poll(&self.config.hooks.get_steering_messages).await?;
                }
                (self.emit)(AgentEvent::TurnStart).await?;
            }

            prepared.append(&mut pending);
            for message in declare_tool_changes(&self.context, prepared) {
                emit_message(&self.emit, message.clone()).await?;
                self.context.messages.push(message.clone());
                self.new_messages.push(message);
            }

            if let Some(hook) = &self.config.hooks.prepare_request {
                let request = PrepareRequestContext {
                    context: self.context.clone(),
                    model: self.config.model.clone(),
                    thinking_level: self.config.options.reasoning.unwrap_or(ThinkingLevel::Off),
                };
                if let Some(update) = hook((request, self.signal.clone())).await? {
                    self.update_request(update.context, update.model, update.thinking_level);
                }
            }

            let assistant = self.stream_response().await?;
            let message = AgentMessage::from(assistant.clone());
            self.new_messages.push(message.clone());
            let hard_exit = matches!(
                assistant.stop_reason,
                StopReason::Error | StopReason::Aborted
            );
            let (results, more_calls) = if hard_exit {
                (Vec::new(), false)
            } else {
                self.tools(&assistant).await?
            };

            let decision = if let Some(hook) = &self.config.hooks.finish_turn {
                hook((
                    self.turn(message.clone(), results.clone()),
                    self.signal.clone(),
                ))
                .await?
            } else {
                None
            };
            (self.emit)(AgentEvent::TurnEnd {
                message: message.clone(),
                tool_results: results.clone(),
            })
            .await?;
            if hard_exit || decision == Some(AgentTurnDecision::End) {
                break;
            }

            pending = poll(&self.config.hooks.get_steering_messages).await?;
            if !more_calls && pending.is_empty() {
                pending = poll(&self.config.hooks.get_follow_up_messages).await?;
                if pending.is_empty() && decision != Some(AgentTurnDecision::Continue) {
                    break;
                }
            }
            last_turn = Some((message, results));
        }
        (self.emit)(AgentEvent::AgentEnd {
            messages: self.new_messages.clone(),
        })
        .await?;
        Ok(self.new_messages)
    }

    fn update_request(
        &mut self,
        context: Option<AgentContext>,
        model: Option<Arc<pixy_ai::types::Model>>,
        level: Option<ThinkingLevel>,
    ) {
        if let Some(context) = context {
            self.context = context;
        }
        if let Some(model) = model {
            self.config.model = model;
        }
        if let Some(level) = level {
            self.config.options.reasoning = (level != ThinkingLevel::Off).then_some(level);
        }
    }

    fn turn(&self, message: AgentMessage, tool_results: Vec<Message>) -> AgentTurnContext {
        AgentTurnContext {
            message,
            tool_results,
            context: self.context.clone(),
            new_messages: self.new_messages.clone(),
        }
    }

    async fn stream_response(&mut self) -> Result<Arc<AssistantMessage>, StreamError> {
        let messages = match &self.config.hooks.transform_context {
            Some(hook) => hook((self.context.messages.clone(), self.signal.clone())).await?,
            None => self.context.messages.clone(),
        };
        let messages = match &self.config.hooks.convert_to_llm {
            Some(hook) => hook(messages).await?,
            None => default_convert_to_llm(messages),
        };

        let mut options = self.config.options.clone();
        if let Some(hook) = &self.config.hooks.get_api_key
            && let Some(key) = hook(self.config.model.provider.clone())
                .await?
                .filter(|key| !key.is_empty())
        {
            options.stream.api_key = Some(key);
        }
        if self.config.disable_attribution {
            options.stream.identity.attribution = None;
        } else if options.stream.identity.attribution.is_none() {
            let (name, url, categories) = DEFAULT_AGENT_IDENTITY;
            options.stream.identity.attribution = Some(ClientAttribution {
                name: name.into(),
                url: url.into(),
                categories: categories
                    .iter()
                    .map(|category| (*category).into())
                    .collect(),
            });
        }
        options.stream.signal = self.signal.clone();
        let mut stream = (self.stream_fn)(
            self.config.model.clone(),
            TranscriptContext { messages },
            options,
        )
        .await?;
        let mut partial_index = None;

        while let Some(event) = stream.next().await {
            use AssistantMessageEvent::*;
            match &event {
                Start { partial } => {
                    let message = AgentMessage::Partial(partial.clone());
                    partial_index = Some(self.context.messages.len());
                    self.context.messages.push(message.clone());
                    (self.emit)(AgentEvent::MessageStart { message }).await?;
                }
                Done { .. } | Error { .. } => break,
                TextStart { partial, .. }
                | TextDelta { partial, .. }
                | TextEnd { partial, .. }
                | ThinkingStart { partial, .. }
                | ThinkingDelta { partial, .. }
                | ThinkingEnd { partial, .. }
                | ToolCallStart { partial, .. }
                | ToolCallDelta { partial, .. }
                | ToolCallEnd { partial, .. } => {
                    if let Some(index) = partial_index {
                        let message = AgentMessage::Partial(partial.clone());
                        self.context.messages[index] = message.clone();
                        (self.emit)(AgentEvent::MessageUpdate {
                            message,
                            assistant_message_event: event,
                        })
                        .await?;
                    }
                }
            }
        }

        let level = self.config.options.reasoning.unwrap_or(ThinkingLevel::Off);
        let final_message = stream.result().await?;
        let assistant = Arc::new(final_message.update(|message| {
            message.metadata.insert(
                "thinkingLevel".into(),
                Value::String(format_thinking(level).into()),
            );
            message.clone()
        }));
        let message = AgentMessage::from(assistant.clone());
        if let Some(index) = partial_index {
            self.context.messages[index] = message.clone();
        } else {
            self.context.messages.push(message.clone());
            (self.emit)(AgentEvent::MessageStart {
                message: message.clone(),
            })
            .await?;
        }
        (self.emit)(AgentEvent::MessageEnd { message }).await?;
        Ok(assistant)
    }

    async fn tools(
        &mut self,
        assistant: &Arc<AssistantMessage>,
    ) -> Result<(Vec<Message>, bool), StreamError> {
        let calls: Vec<_> = assistant
            .content
            .iter()
            .filter_map(|content| match content {
                AssistantContent::ToolCall(call) => Some(call),
                _ => None,
            })
            .collect();
        let batch = ToolBatch {
            assistant,
            context: &self.context,
            hooks: &self.config.hooks.tool_calls,
            signal: self.signal.clone(),
            emit: &self.emit,
        };
        let (results, more_calls) = if assistant.stop_reason == StopReason::Length {
            batch.truncated(calls).await?
        } else if self.config.tool_execution == ToolExecutionMode::Sequential
            || calls.iter().any(|call| {
                find_tool(self.context.executable_tools(), call)
                    .is_some_and(|tool| tool.execution_mode == Some(ToolExecutionMode::Sequential))
            })
        {
            batch.sequential(calls).await?
        } else {
            batch.parallel(calls).await?
        };
        self.context
            .messages
            .extend(results.iter().cloned().map(AgentMessage::from));
        self.new_messages
            .extend(results.iter().cloned().map(AgentMessage::from));
        Ok((results, more_calls))
    }
}

pub fn default_convert_to_llm(messages: Vec<AgentMessage>) -> Vec<Message> {
    messages
        .into_iter()
        .filter_map(|message| match message {
            AgentMessage::Llm(message) => Some(message),
            AgentMessage::Partial(message) => {
                Some(Message::Assistant(Arc::new(message.read(Clone::clone))))
            }
            AgentMessage::Custom(_) => None,
        })
        .collect()
}

fn format_thinking(level: ThinkingLevel) -> &'static str {
    match level {
        ThinkingLevel::Off => "off",
        ThinkingLevel::Minimal => "minimal",
        ThinkingLevel::Low => "low",
        ThinkingLevel::Medium => "medium",
        ThinkingLevel::High => "high",
        ThinkingLevel::Xhigh => "xhigh",
        ThinkingLevel::Max => "max",
    }
}

async fn poll(hook: &Option<PollMessages>) -> Result<Vec<AgentMessage>, StreamError> {
    match hook {
        Some(hook) => hook(()).await,
        None => Ok(Vec::new()),
    }
}

async fn emit_message(emit: &AgentEventSink, message: AgentMessage) -> Result<(), StreamError> {
    emit(AgentEvent::MessageStart {
        message: message.clone(),
    })
    .await?;
    emit(AgentEvent::MessageEnd { message }).await
}

fn declare_tool_changes(
    context: &AgentContext,
    mut pending: Vec<AgentMessage>,
) -> Vec<AgentMessage> {
    let last_system = pending.iter().rposition(AgentMessage::is_system);
    let previous = pixy_ai::utils::transcript::get_current_tools(
        context
            .messages
            .iter()
            .chain(
                pending
                    .iter()
                    .enumerate()
                    .filter_map(|(index, message)| (Some(index) != last_system).then_some(message)),
            )
            .filter_map(AgentMessage::as_llm),
    );
    let current: Vec<_> = context
        .executable_tools()
        .iter()
        .map(|tool| tool.declaration())
        .collect();
    let old_by_name: HashMap<_, _> = previous
        .iter()
        .map(|tool| (tool.name.as_str(), tool))
        .collect();
    let new_by_name: HashMap<_, _> = current
        .iter()
        .map(|tool| (tool.name.as_str(), *tool))
        .collect();
    let added: Vec<_> = current
        .into_iter()
        .filter(|tool| {
            old_by_name
                .get(tool.name.as_str())
                .is_none_or(|old| !same_declaration(old, tool))
        })
        .cloned()
        .collect();
    let removed: Vec<_> = previous
        .iter()
        .filter(|tool| {
            new_by_name
                .get(tool.name.as_str())
                .is_none_or(|new| !same_declaration(tool, new))
        })
        .map(|tool| ToolReference {
            name: tool.name.clone(),
        })
        .collect();

    if let Some(index) = last_system {
        if let AgentMessage::Llm(Message::System(system)) = &mut pending[index]
            && !(added.is_empty()
                && removed.is_empty()
                && system.tools_added.is_empty()
                && system.tools_removed.is_empty())
        {
            let system = Arc::make_mut(system);
            system.tools_added = added;
            system.tools_removed = removed;
        }
    } else if !(added.is_empty() && removed.is_empty()) {
        pending.insert(
            0,
            Message::System(Arc::new(SystemMessage {
                content: Content::Text(String::new()),
                sections: Default::default(),
                tools_added: added,
                tools_removed: removed,
                timestamp: now_ms(),
            }))
            .into(),
        );
    }
    pending
}

fn same_declaration(left: &Tool, right: &Tool) -> bool {
    std::ptr::eq(left, right)
        || serde_json::to_string(left).ok() == serde_json::to_string(right).ok()
}

fn aborted(signal: &Option<CancellationToken>) -> bool {
    signal.as_ref().is_some_and(CancellationToken::is_cancelled)
}

fn find_tool<'a>(tools: &'a [Arc<AgentTool>], call: &AgentToolCall) -> Option<&'a Arc<AgentTool>> {
    tools
        .iter()
        .find(|tool| tool.declaration().name == call.name)
}

pub struct RunToolCallOptions<'a> {
    pub tools: &'a [Arc<AgentTool>],
    pub assistant_message: Arc<AssistantMessage>,
    pub context: &'a AgentContext,
    pub hooks: &'a ToolCallHooks,
    pub signal: Option<CancellationToken>,
    pub on_update: Option<ToolUpdateSink>,
}

pub async fn run_tool_call(
    call: AgentToolCall,
    options: RunToolCallOptions<'_>,
) -> AgentToolCallOutcome {
    let RunToolCallOptions {
        tools,
        assistant_message,
        context,
        hooks,
        signal,
        on_update,
    } = options;
    match prepare_tool(
        &call,
        find_tool(tools, &call),
        &assistant_message,
        context,
        hooks,
        &signal,
    )
    .await
    {
        Preparation::Immediate(outcome) => outcome,
        Preparation::Ready(prepared) => {
            execute_tool(prepared, hooks, signal, on_update, false).await
        }
    }
}

struct PreparedCall {
    tool: Arc<AgentTool>,
    input: BeforeToolCallContext,
}

enum Preparation {
    Immediate(AgentToolCallOutcome),
    Ready(PreparedCall),
}

async fn prepare_tool(
    call: &AgentToolCall,
    tool: Option<&Arc<AgentTool>>,
    assistant: &Arc<AssistantMessage>,
    context: &AgentContext,
    hooks: &ToolCallHooks,
    signal: &Option<CancellationToken>,
) -> Preparation {
    if aborted(signal) {
        return Preparation::Immediate(failure(call, "Operation aborted"));
    }
    let Some(tool) = tool else {
        return Preparation::Immediate(failure(call, format!("Tool {} not found", call.name)));
    };
    let args = match validate_tool(tool, call) {
        Ok(args) => args,
        Err(error) => return Preparation::Immediate(failure(call, error.message)),
    };
    let mut input = BeforeToolCallContext {
        assistant_message: assistant.clone().into(),
        tool_call: call.clone(),
        args,
        context: context.clone(),
    };
    if let Some(hook) = &hooks.before_tool_call {
        match hook(&mut input, signal.clone()).await {
            Err(error) => return Preparation::Immediate(failure(call, error.message)),
            Ok(_) if aborted(signal) => {
                return Preparation::Immediate(failure(call, "Operation aborted"));
            }
            Ok(Some(decision)) if decision.block => {
                let mut outcome = failure(
                    call,
                    decision
                        .reason
                        .filter(|reason| !reason.is_empty())
                        .unwrap_or_else(|| "Tool execution was blocked".into()),
                );
                outcome.result.terminate = decision.terminate.filter(|terminate| *terminate);
                return Preparation::Immediate(outcome);
            }
            Ok(_) => {}
        }
    }
    input.tool_call = call.clone();
    Preparation::Ready(PreparedCall {
        tool: tool.clone(),
        input,
    })
}

fn validate_tool(tool: &AgentTool, call: &AgentToolCall) -> Result<Value, StreamError> {
    let input = match &tool.prepare_arguments {
        Some(prepare) => prepare(call.arguments.clone())?,
        None => call.arguments.clone(),
    };
    if let Some(error) = call
        .arguments_error
        .as_deref()
        .filter(|error| !error.is_empty())
    {
        return Err(StreamError::new(format!(
            "Invalid arguments for tool \"{}\": {error}",
            call.name
        )));
    }
    let validator = tool
        .validator
        .get_or_init(|| {
            pixy_schema::compile_coercing(
                tool.declaration().parameters.clone(),
                pixy_schema::CompileOptions {
                    formats: pixy_schema::formats::formats(),
                    unresolved_refs: pixy_schema::UnresolvedRefs::Reject,
                    ..Default::default()
                },
            )
        })
        .as_ref()
        .map_err(|error| StreamError::new(error.clone()))?;
    validator
        .parse(&pixy_schema::Value::from(input.clone()))
        .map(|value| schema_json(&value))
        .map_err(|errors| {
            let mut lines = Vec::new();
            for error in errors {
                let path = error.path.strip_prefix('/').map_or_else(
                    || "root".into(),
                    |path| {
                        path.split('/')
                            .map(|part| part.replace("~1", "/").replace("~0", "~"))
                            .collect::<Vec<_>>()
                            .join(".")
                    },
                );
                lines.push(format!("  - {path}: {}", error.message));
            }
            let args = serde_json::to_string_pretty(&input).unwrap_or_else(|_| input.to_string());
            StreamError::new(format!(
                "Validation failed for tool \"{}\":\n{}\n\nReceived arguments:\n{args}",
                call.name,
                lines.join("\n")
            ))
        })
}

fn schema_json(value: &pixy_schema::Value) -> Value {
    use pixy_schema::Value as Schema;
    match value {
        Schema::Bool(value) => Value::Bool(*value),
        Schema::Number(value)
            if value.fract() == 0.0
                && value.abs() <= 9_007_199_254_740_991.0
                && (*value != 0.0 || value.is_sign_positive()) =>
        {
            Value::from(*value as i64)
        }
        Schema::Number(value) => Value::from(*value),
        Schema::String(value) => Value::String(String::from_utf16_lossy(&value.units())),
        Schema::Array(array) => Value::Array(array.iter().map(schema_json).collect()),
        Schema::Object(object) => Value::Object(
            object
                .iter()
                .filter(|(_, value)| !matches!(value, Schema::Undefined))
                .map(|(key, value)| (key.clone(), schema_json(value)))
                .collect(),
        ),
        _ => Value::Null,
    }
}

fn error_tool_result(message: impl Into<String>) -> AgentToolResult {
    AgentToolResult {
        content: Some(vec![InputContent::Text(TextContent {
            text: message.into(),
            text_signature: None,
        })]),
        details: Some(Value::Object(Map::new())),
        ..Default::default()
    }
}

fn failure(call: &AgentToolCall, message: impl Into<String>) -> AgentToolCallOutcome {
    AgentToolCallOutcome {
        tool_call: call.clone(),
        result: error_tool_result(message),
        is_error: true,
        duration_ms: None,
    }
}

async fn execute_tool(
    prepared: PreparedCall,
    hooks: &ToolCallHooks,
    signal: Option<CancellationToken>,
    on_update: Option<ToolUpdateSink>,
    concurrent: bool,
) -> AgentToolCallOutcome {
    let PreparedCall { tool, input } = prepared;
    let (send, mut receive) = mpsc::unbounded_channel();
    let updates = Arc::new(Mutex::new(Some(send)));
    let producer = updates.clone();
    let callback = Arc::new(move |result| {
        if let Some(sender) = &*producer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            let _ = sender.send(result);
        }
    });
    let execute = async {
        let start = Instant::now();
        let result = (tool.execute)(ToolExecution {
            tool_call_id: input.tool_call.id.clone(),
            args: input.args.clone(),
            signal: signal.clone(),
            on_update: callback,
        })
        .await;
        let duration = start.elapsed().as_secs_f64() * 1000.0;
        updates
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        (result, duration.round() as u64)
    };
    let dispatch = async {
        let mut pending = FuturesUnordered::new();
        let mut errors = Vec::new();
        let mut open = true;
        while open || !pending.is_empty() {
            tokio::select! {
                update = receive.recv(), if open => match update {
                    Some(update) => {
                        if let Some(sink) = &on_update {
                            pending.push(sink(update));
                        }
                    }
                    None => open = false,
                },
                reply = pending.next(), if !pending.is_empty() => {
                    if let Some(Err(error)) = reply {
                        errors.push(error);
                    }
                },
            }
        }
        errors.into_iter().next()
    };
    let ((result, duration_ms), update_error) = futures::join!(execute, dispatch);
    let result = match update_error {
        Some(error) => Err(error),
        None => result,
    };
    let (mut result, mut is_error) = match result {
        Ok(result) => {
            let is_error = result.is_error == Some(true);
            (result, is_error)
        }
        Err(error) => (error_tool_result(error.message), true),
    };

    if concurrent {
        tokio::task::yield_now().await;
    }
    let tool_call = input.tool_call.clone();
    if let Some(hook) = &hooks.after_tool_call {
        let call = AfterToolCallContext {
            call: input,
            result: result.clone(),
            is_error,
        };
        match hook((call, signal)).await {
            Ok(Some(update)) => {
                if let Some(value) = update.structured_content.filter(|value| !value.is_null()) {
                    result.structured_content = Some(value);
                } else if update.content.is_some() {
                    result.structured_content = None;
                }
                result.content = update.content.or(result.content);
                result.details = update
                    .details
                    .filter(|value| !value.is_null())
                    .or(result.details);
                result.usage = update.usage.or(result.usage);
                result.terminate = update.terminate.or(result.terminate);
                is_error = update.is_error.unwrap_or(is_error);
            }
            Ok(None) => {}
            Err(error) => {
                result = error_tool_result(error.message);
                is_error = true;
            }
        }
    }
    AgentToolCallOutcome {
        tool_call,
        result,
        is_error,
        duration_ms: Some(duration_ms),
    }
}

struct ToolBatch<'a> {
    assistant: &'a Arc<AssistantMessage>,
    context: &'a AgentContext,
    hooks: &'a ToolCallHooks,
    signal: Option<CancellationToken>,
    emit: &'a AgentEventSink,
}

type BatchResult = Result<(Vec<Message>, bool), StreamError>;

impl ToolBatch<'_> {
    async fn prepare(&self, call: &AgentToolCall) -> Result<Preparation, StreamError> {
        self.start(call).await?;
        Ok(prepare_tool(
            call,
            find_tool(self.context.executable_tools(), call),
            self.assistant,
            self.context,
            self.hooks,
            &self.signal,
        )
        .await)
    }

    async fn start(&self, call: &AgentToolCall) -> Result<(), StreamError> {
        (self.emit)(AgentEvent::ToolExecutionStart {
            tool_call_id: call.id.clone(),
            tool_name: call.name.clone(),
            args: call.arguments.clone(),
        })
        .await
    }

    async fn end(&self, outcome: &AgentToolCallOutcome) -> Result<(), StreamError> {
        (self.emit)(AgentEvent::ToolExecutionEnd {
            tool_call_id: outcome.tool_call.id.clone(),
            tool_name: outcome.tool_call.name.clone(),
            result: outcome.result.clone(),
            is_error: outcome.is_error,
            duration_ms: outcome.duration_ms,
        })
        .await
    }

    async fn execute(&self, prepared: PreparedCall, concurrent: bool) -> AgentToolCallOutcome {
        let emit = self.emit.clone();
        let call = prepared.input.tool_call.clone();
        let on_update: ToolUpdateSink = Arc::new(move |result| {
            emit(AgentEvent::ToolExecutionUpdate {
                tool_call_id: call.id.clone(),
                tool_name: call.name.clone(),
                args: call.arguments.clone(),
                partial_result: result,
            })
        });
        execute_tool(
            prepared,
            self.hooks,
            self.signal.clone(),
            Some(on_update),
            concurrent,
        )
        .await
    }

    async fn message(&self, outcome: AgentToolCallOutcome) -> Result<Message, StreamError> {
        let mut metadata = Map::new();
        if let Some(details) = outcome.result.details {
            metadata.insert("details".into(), details);
        }
        if let Some(usage) = outcome.result.usage {
            metadata.insert(
                "usage".into(),
                serde_json::to_value(usage).map_err(|error| StreamError::new(error.to_string()))?,
            );
        }
        if let Some(duration) = outcome.duration_ms {
            metadata.insert("durationMs".into(), Value::from(duration));
        }
        let message = Message::ToolResult(Arc::new(ToolResultMessage {
            tool_call_id: outcome.tool_call.id,
            tool_name: outcome.tool_call.name,
            content: outcome.result.content.unwrap_or_default(),
            is_error: outcome.is_error,
            timestamp: now_ms(),
            metadata,
        }));
        emit_message(self.emit, message.clone().into()).await?;
        Ok(message)
    }

    async fn truncated(&self, calls: Vec<&AgentToolCall>) -> BatchResult {
        let mut messages = Vec::new();
        for call in calls {
            self.start(call).await?;
            let outcome = failure(
                call,
                format!(
                    "Tool call \"{}\" was not executed: the response hit the output token limit, so its arguments may be truncated. Re-issue the tool call with complete arguments.",
                    call.name
                ),
            );
            self.end(&outcome).await?;
            messages.push(self.message(outcome).await?);
        }
        let more = !messages.is_empty();
        Ok((messages, more))
    }

    async fn sequential(&self, calls: Vec<&AgentToolCall>) -> BatchResult {
        let mut more = false;
        let mut messages = Vec::new();
        for call in calls {
            let outcome = match self.prepare(call).await? {
                Preparation::Immediate(outcome) => outcome,
                Preparation::Ready(prepared) => self.execute(prepared, false).await,
            };
            self.end(&outcome).await?;
            more |= outcome.result.terminate != Some(true);
            messages.push(self.message(outcome).await?);
        }
        Ok((messages, more))
    }

    async fn parallel(&self, calls: Vec<&AgentToolCall>) -> BatchResult {
        let mut completed = Vec::with_capacity(calls.len());
        let mut executions = FuturesUnordered::new();
        for (index, call) in calls.into_iter().enumerate() {
            match self.prepare(call).await? {
                Preparation::Immediate(outcome) => {
                    self.end(&outcome).await?;
                    completed.push((index, outcome));
                }
                Preparation::Ready(prepared) => executions.push(async move {
                    let outcome = if aborted(&self.signal) {
                        failure(&prepared.input.tool_call, "Operation aborted")
                    } else {
                        self.execute(prepared, true).await
                    };
                    self.end(&outcome).await?;
                    Ok::<_, StreamError>((index, outcome))
                }),
            }
        }

        while let Some(outcome) = executions.next().await {
            completed.push(outcome?);
        }
        completed.sort_unstable_by_key(|(index, _)| *index);
        let mut more = false;
        let mut messages = Vec::with_capacity(completed.len());
        for (_, outcome) in completed {
            more |= outcome.result.terminate != Some(true);
            messages.push(self.message(outcome).await?);
        }
        Ok((messages, more))
    }
}
