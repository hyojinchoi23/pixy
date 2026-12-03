#[path = "anthropic_messages/auth.rs"]
mod auth;
#[path = "anthropic_messages/request.rs"]
mod request;
#[path = "anthropic_messages/streaming.rs"]
mod streaming;
#[path = "anthropic_messages/threads.rs"]
mod threads;

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

use bytes::Bytes;
use futures::{StreamExt, future::BoxFuture, stream};
use pixy_ai::{
    api::anthropic_messages::{self, AnthropicOptions},
    types::{
        AssistantMessageEvent, Message, Model, SharedAssistantMessage, StreamError, Tool,
        TranscriptContext,
    },
    utils::http::{Fetch, HttpHeaders, HttpRequest, HttpResponse, HttpResponseInfo},
};
use serde_json::{Value, json};

struct Reply {
    status: u16,
    headers: HttpHeaders,
    text: String,
}

#[derive(Default)]
struct RecordingFetch {
    requests: Mutex<Vec<HttpRequest>>,
    responses: Mutex<VecDeque<Reply>>,
}

impl RecordingFetch {
    fn push(&self, reply: Reply) {
        self.responses
            .lock()
            .expect("response lock")
            .push_back(reply);
    }

    fn requests(&self) -> Vec<HttpRequest> {
        self.requests.lock().expect("request lock").clone()
    }
}

impl Fetch for RecordingFetch {
    fn fetch<'a>(
        &'a self,
        request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        Box::pin(async move {
            let index = {
                let mut requests = self.requests.lock().expect("request lock");
                requests.push(request.clone());
                requests.len()
            };
            let reply = self
                .responses
                .lock()
                .expect("response lock")
                .pop_front()
                .unwrap_or_else(|| {
                    let id = format!("msg_{index}");
                    let model = request.body["model"].as_str().unwrap_or("claude-test");
                    sse([
                        start(&id, model, json!({"input_tokens":10,"output_tokens":0})),
                        block(0, json!({"type":"text","text":"answer"})),
                        stop_block(0),
                        message_delta("end_turn", json!({"output_tokens":1})),
                        end(),
                    ])
                });
            let body = Box::pin(stream::iter([Ok(Bytes::from(reply.text))]));
            Ok(HttpResponse {
                info: HttpResponseInfo {
                    status: reply.status,
                    headers: reply.headers,
                },
                body: Some(body),
            })
        })
    }
}

fn model(compat: Value) -> Model {
    serde_json::from_value(json!({
        "id":"claude-test","name":"Claude Test","api":"anthropic-messages","provider":"anthropic",
        "baseUrl":"http://mock.test","input":["text","image"],"reasoning":false,
        "cost":{"input":1,"output":2,"cacheRead":0.1,"cacheWrite":1.25},
        "contextWindow":128000,"maxTokens":4096,"compat":compat,
    }))
    .expect("model")
}

fn context_with(messages: Vec<Message>, tools: Vec<Arc<Tool>>) -> TranscriptContext {
    pixy_ai::utils::transcript::normalize_context(pixy_ai::types::Context {
        messages,
        system_prompt: Some("System prompt.".into()),
        tools,
    })
}

fn context() -> TranscriptContext {
    context_with(vec![user("Hello")], vec![])
}

fn user(text: &str) -> Message {
    message(json!({"role":"user","content":text}))
}

fn message(mut props: Value) -> Message {
    props["timestamp"] = json!(1);
    serde_json::from_value(props).expect("message")
}

fn tool(name: &str, parameters: Value, strict: Option<&str>) -> Arc<Tool> {
    Arc::new(Tool {
        name: name.into(),
        description: format!("Tool {name}"),
        parameters,
        constrained_sampling: strict.map(|strict| {
            serde_json::from_value(json!({"type":"json_schema","strict":strict})).expect("sampling")
        }),
    })
}

fn regular_tool(name: &str) -> Arc<Tool> {
    tool(
        name,
        json!({"type":"object","properties":{"value":{"type":"string"}},"required":["value"]}),
        None,
    )
}

fn harness() -> (Arc<RecordingFetch>, AnthropicOptions) {
    let fetch = Arc::new(RecordingFetch::default());
    let mut options = AnthropicOptions::default();
    options.stream.api_key = Some("test-key".into());
    options.stream.fetch = Some(fetch.clone());
    options.stream.session_resources = Some(Arc::default());
    (fetch, options)
}

async fn run(
    model: &Model,
    context: TranscriptContext,
    options: AnthropicOptions,
) -> (Vec<AssistantMessageEvent>, SharedAssistantMessage) {
    let mut stream = anthropic_messages::stream(Arc::new(model.clone()), context, options);
    let events = (&mut stream).collect().await;
    (events, stream.result().await.expect("stream result"))
}

fn sse(events: impl IntoIterator<Item = Value>) -> Reply {
    let text = events
        .into_iter()
        .map(|event| {
            format!(
                "event: {}\ndata: {event}\n\n",
                event["type"].as_str().expect("event type")
            )
        })
        .collect();
    Reply {
        status: 200,
        headers: HttpHeaders::from([("content-type".into(), "text/event-stream".into())]),
        text,
    }
}

fn start(id: &str, model: &str, usage: Value) -> Value {
    json!({"type":"message_start","message":{"id":id,"model":model,"usage":usage}})
}

fn block(index: usize, block: Value) -> Value {
    json!({"type":"content_block_start","index":index,"content_block":block})
}

fn delta(index: usize, delta: Value) -> Value {
    json!({"type":"content_block_delta","index":index,"delta":delta})
}

fn stop_block(index: usize) -> Value {
    json!({"type":"content_block_stop","index":index})
}

fn message_delta(reason: &str, usage: Value) -> Value {
    json!({"type":"message_delta","delta":{"stop_reason":reason},"usage":usage})
}

fn end() -> Value {
    json!({"type":"message_stop"})
}

fn response_error(status: u16, kind: &str, message: &str, code: Option<&str>) -> Reply {
    let mut body = json!({"type":"error","error":{"type":kind,"message":message}});
    if let Some(code) = code {
        body["error"]["details"] = json!({"error_code":code});
    }
    Reply {
        status,
        headers: HttpHeaders::new(),
        text: body.to_string(),
    }
}

fn wire(reply: &SharedAssistantMessage) -> Value {
    serde_json::to_value(reply).expect("wire message")
}

fn history(reply: &SharedAssistantMessage) -> Message {
    serde_json::from_value(wire(reply)).expect("history message")
}
