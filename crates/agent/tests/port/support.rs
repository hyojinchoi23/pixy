use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard},
};

use pixy_agent::*;
use pixy_ai::types::{
    AssistantContent, AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream,
    Message, Model, SimpleStreamOptions, StopReason, StreamError, TextContent, Tool,
    TranscriptContext,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

pub fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().expect("test mutex")
}

pub fn decode<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).expect("fixture decodes")
}

pub fn model_named(name: &str) -> Arc<Model> {
    Arc::new(decode(json!({
        "id": name, "name": name, "api":"openai-responses", "provider":"openai",
        "baseUrl":"https://example.invalid", "reasoning":true, "input":["text"],
        "cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0},
        "contextWindow":128000,"maxTokens":8192,
    })))
}

pub fn user(text: &str) -> AgentMessage {
    message("user", text)
}

pub fn message(role: &str, text: &str) -> AgentMessage {
    decode(json!({"role":role,"content":text,"timestamp":1}))
}

pub fn assistant(content: Vec<AssistantContent>, reason: StopReason) -> AssistantMessage {
    AssistantMessage {
        content,
        stop_reason: reason,
        api: "openai-responses".into(),
        provider: "openai".into(),
        model: "mock".into(),
        usage: Default::default(),
        timestamp: 1,
        response_model: None,
        response_id: None,
        raw_stop_reason: None,
        duration_ms: None,
        error_message: None,
        error_info: None,
        metadata: Default::default(),
    }
}

pub fn answer(text: &str) -> AssistantMessage {
    assistant(
        vec![AssistantContent::Text(TextContent::from(text))],
        StopReason::Stop,
    )
}

pub fn call(id: &str, name: &str, args: Value) -> AssistantContent {
    AssistantContent::ToolCall(decode(json!({"id":id,"name":name,"arguments":args})))
}

pub fn echo_call(id: &str) -> AssistantContent {
    call(id, "echo", json!({"value":id}))
}

pub fn calls(ids: &[&str]) -> AssistantMessage {
    assistant(
        ids.iter().map(|id| echo_call(id)).collect(),
        StopReason::ToolUse,
    )
}

pub fn tool(name: &str, schema: Value, execute: ToolExecute) -> AgentTool {
    AgentTool::new(
        Tool {
            name: name.into(),
            description: format!("Run {name}"),
            parameters: schema,
            constrained_sampling: None,
        },
        name,
        execute,
    )
}

pub fn echo(execute: ToolExecute) -> AgentTool {
    tool(
        "echo",
        json!({
            "type":"object","properties":{"value":{"type":"string"}},
            "required":["value"],"additionalProperties":false,
        }),
        execute,
    )
}

pub fn result(text: &str) -> AgentToolResult {
    decode(json!({"content":[{"type":"text","text":text}],"details":{}}))
}

pub fn text(message: &Value) -> &str {
    message["content"]
        .as_str()
        .or_else(|| message["content"][0]["text"].as_str())
        .unwrap_or_default()
}

pub fn immediate() -> ToolExecute {
    Arc::new(|input| {
        Box::pin(async move { Ok(result(input.args["value"].as_str().unwrap_or_default())) })
    })
}

pub fn failing_tool() -> ToolExecute {
    Arc::new(|_| panic!("unexpected tool execution"))
}

pub fn simple_config() -> AgentLoopConfig {
    AgentLoopConfig::new(model_named("test"))
}

pub fn finish_response(response: AssistantMessage) -> AssistantMessageEventStream {
    let (sender, stream) = AssistantMessageEventStream::channel();
    let reason = response.stop_reason;
    let response = pixy_ai::types::SharedAssistantMessage::new(response);
    let event = match reason {
        StopReason::Error | StopReason::Aborted => AssistantMessageEvent::Error {
            reason,
            error: response.clone(),
        },
        _ => AssistantMessageEvent::Done {
            reason,
            message: response.clone(),
        },
    };
    sender.finish(event, response);
    stream
}

pub struct Request {
    pub model: Arc<Model>,
    pub context: TranscriptContext,
    pub options: SimpleStreamOptions,
}

impl Request {
    pub fn users(&self) -> Vec<String> {
        self.context
            .messages
            .iter()
            .filter(|message| matches!(message, Message::User(_)))
            .map(|message| {
                let value = json!(message);
                text(&value).to_owned()
            })
            .collect()
    }
}

pub type Requests = Arc<Mutex<Vec<Request>>>;

pub fn scripted(answers: Vec<AssistantMessage>) -> (StreamFn, Requests) {
    let requests = Requests::default();
    let recorded = requests.clone();
    let answers = Mutex::new(VecDeque::from(answers));
    let stream: StreamFn = Arc::new(move |model, context, options| {
        lock(&recorded).push(Request {
            model,
            context,
            options,
        });
        let response = lock(&answers).pop_front();
        Box::pin(async move {
            response
                .map(finish_response)
                .ok_or_else(|| StreamError::new("unexpected provider request"))
        })
    });
    (stream, requests)
}

#[derive(Default)]
pub struct Events(Arc<Mutex<Vec<Value>>>);

impl Events {
    pub fn sink(&self) -> AgentEventSink {
        let log = self.0.clone();
        Arc::new(move |event| {
            lock(&log).push(json!(event));
            Box::pin(async { Ok(()) })
        })
    }

    pub fn all(&self) -> Vec<Value> {
        lock(&self.0).clone()
    }

    pub fn kinds(&self) -> Vec<String> {
        self.all()
            .iter()
            .map(|event| event["type"].as_str().expect("type").to_owned())
            .collect()
    }

    pub fn matching(&self, kind: &str) -> Vec<Value> {
        self.all()
            .into_iter()
            .filter(|event| event["type"] == kind)
            .collect()
    }

    pub fn tool_ids(&self, kind: &str) -> Vec<String> {
        self.matching(kind)
            .iter()
            .map(|event| event["toolCallId"].as_str().expect("id").to_owned())
            .collect()
    }
}

pub async fn run(
    config: AgentLoopConfig,
    context: AgentContext,
    stream: StreamFn,
) -> (Events, Vec<AgentMessage>) {
    run_with(config, context, stream, None, None).await
}

pub async fn run_with(
    config: AgentLoopConfig,
    context: AgentContext,
    stream: StreamFn,
    signal: Option<CancellationToken>,
    observe: Option<AgentEventSink>,
) -> (Events, Vec<AgentMessage>) {
    let events = Events::default();
    let sink = events.sink();
    let emit: AgentEventSink = Arc::new(move |event| {
        let output = sink(event.clone());
        let observe = observe.clone();
        Box::pin(async move {
            output.await?;
            if let Some(observe) = observe {
                observe(event).await?;
            }
            Ok(())
        })
    });
    let messages = run_agent_loop(
        vec![user("go")],
        context,
        config,
        emit,
        signal,
        Some(stream),
    )
    .await
    .expect("loop succeeds");
    (events, messages)
}

pub fn context(tool: AgentTool) -> AgentContext {
    AgentContext {
        tools: Some(vec![Arc::new(tool)]),
        ..Default::default()
    }
}

pub fn results(messages: &[AgentMessage]) -> Vec<Value> {
    messages
        .iter()
        .filter(|message| matches!(message.as_llm(), Some(Message::ToolResult(_))))
        .map(|message| json!(message))
        .collect()
}

pub fn roles(messages: &[AgentMessage]) -> Vec<String> {
    messages
        .iter()
        .map(|message| json!(message)["role"].as_str().expect("role").to_owned())
        .collect()
}
