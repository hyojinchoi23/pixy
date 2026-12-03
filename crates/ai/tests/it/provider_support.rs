use std::sync::{Arc, Mutex};

use bytes::Bytes;
use futures::{StreamExt, future::BoxFuture, stream};
use pixy_ai::{
    api::{
        google_generative_ai::{self, GoogleOptions},
        google_vertex::{self, GoogleVertexOptions},
    },
    types::{
        AssistantMessageEvent, AssistantMessageEventStream, Context, Message, Model,
        SharedAssistantMessage, SimpleStreamOptions, StreamError, StreamHooks, Tool,
        TranscriptContext,
    },
    utils::{
        http::{Fetch, HttpHeaders, HttpRequest, HttpResponse, HttpResponseInfo},
        transcript::normalize_context,
    },
};
use serde_json::{Value, json};

pub enum Body {
    Chunks(Vec<Vec<u8>>),
    Timed(Vec<(std::time::Duration, Vec<u8>)>),
    Pending,
}

pub struct Reply {
    pub status: u16,
    pub headers: HttpHeaders,
    pub body: Body,
    pub hang: bool,
}

impl Reply {
    pub fn sse(text: impl Into<String>) -> Self {
        Self::with_status(200, text).header("content-type", "text/event-stream")
    }

    pub fn chunks(chunks: Vec<Vec<u8>>) -> Self {
        Self {
            status: 200,
            headers: HttpHeaders::from([("content-type".into(), "text/event-stream".into())]),
            body: Body::Chunks(chunks),
            hang: false,
        }
    }

    pub fn timed(chunks: Vec<(std::time::Duration, Vec<u8>)>) -> Self {
        Self {
            status: 200,
            headers: HttpHeaders::from([("content-type".into(), "text/event-stream".into())]),
            body: Body::Timed(chunks),
            hang: false,
        }
    }

    pub fn pending() -> Self {
        Self {
            status: 200,
            headers: HttpHeaders::from([("content-type".into(), "text/event-stream".into())]),
            body: Body::Pending,
            hang: false,
        }
    }

    pub fn hang() -> Self {
        Self {
            hang: true,
            ..Self::pending()
        }
    }

    pub fn with_status(status: u16, text: impl Into<String>) -> Self {
        Self {
            status,
            headers: HttpHeaders::new(),
            body: Body::Chunks(vec![text.into().into_bytes()]),
            hang: false,
        }
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.insert(name.into(), value.into());
        self
    }
}

type Handler = Box<dyn Fn(usize, &HttpRequest) -> Reply + Send + Sync>;

pub struct Script {
    requests: Mutex<Vec<HttpRequest>>,
    handler: Handler,
}

impl Script {
    pub fn new(
        handler: impl Fn(usize, &HttpRequest) -> Reply + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            requests: Mutex::default(),
            handler: Box::new(handler),
        })
    }

    pub fn constant(reply: impl Fn() -> Reply + Send + Sync + 'static) -> Arc<Self> {
        Self::new(move |_, _| reply())
    }

    pub fn requests(&self) -> Vec<HttpRequest> {
        self.requests.lock().expect("request lock").clone()
    }
}

impl Fetch for Script {
    fn fetch<'a>(
        &'a self,
        request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        let index = {
            let mut requests = self.requests.lock().expect("request lock");
            requests.push(request.clone());
            requests.len() - 1
        };
        let reply = (self.handler)(index, request);
        Box::pin(async move {
            if reply.hang {
                futures::future::pending::<()>().await;
            }
            let body = match reply.body {
                Body::Chunks(chunks) => Box::pin(stream::iter(
                    chunks.into_iter().map(|chunk| Ok(Bytes::from(chunk))),
                )) as _,
                Body::Timed(chunks) => Box::pin(stream::unfold(
                    chunks.into_iter(),
                    |mut chunks| async move {
                        let (delay, chunk) = chunks.next()?;
                        tokio::time::sleep(delay).await;
                        Some((Ok(Bytes::from(chunk)), chunks))
                    },
                )) as _,
                Body::Pending => Box::pin(stream::pending()) as _,
            };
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

pub fn data_events(events: impl IntoIterator<Item = Value>) -> String {
    events
        .into_iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect()
}

pub fn model(props: Value) -> Model {
    let mut model = json!({
        "name": "Test Model",
        "baseUrl": "https://example.com",
        "reasoning": false,
        "input": ["text"],
        "cost": { "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0 },
        "contextWindow": 128000,
        "maxTokens": 8192,
    });
    for (key, value) in props.as_object().expect("model props") {
        model[key] = value.clone();
    }
    if model["name"] == "Test Model" && model["id"].is_string() {
        model["name"] = model["id"].clone();
    }
    serde_json::from_value(model).expect("model")
}

pub fn message(mut props: Value) -> Message {
    if props.get("timestamp").is_none() {
        props["timestamp"] = json!(1);
    }
    serde_json::from_value(props).expect("message")
}

pub fn context(messages: Vec<Message>, tools: Vec<Arc<Tool>>) -> TranscriptContext {
    normalize_context(Context {
        messages,
        system_prompt: None,
        tools,
    })
}

pub fn user_context(text: &str) -> TranscriptContext {
    context(vec![message(json!({"role":"user","content":text}))], vec![])
}

pub fn assistant(api: &str, provider: &str, model: &str, content: Value) -> Message {
    message(json!({
        "role": "assistant",
        "content": content,
        "api": api,
        "provider": provider,
        "model": model,
        "usage": {
            "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
            "cost": { "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0 },
        },
        "stopReason": "toolUse",
    }))
}

pub async fn collect(
    mut stream: AssistantMessageEventStream,
) -> (Vec<AssistantMessageEvent>, SharedAssistantMessage) {
    let events = (&mut stream).collect().await;
    (events, stream.result().await.expect("stream result"))
}

pub fn wire(message: &SharedAssistantMessage) -> Value {
    serde_json::to_value(message).expect("wire message")
}

#[derive(Default)]
pub struct Capture {
    pub payloads: Mutex<Vec<Value>>,
    pub events: Mutex<Vec<Value>>,
    pub responses: Mutex<Vec<HttpResponseInfo>>,
    pub fail_payload: bool,
}

impl Capture {
    pub fn failing() -> Arc<Self> {
        Arc::new(Self {
            fail_payload: true,
            ..Default::default()
        })
    }

    pub fn payload(&self) -> Value {
        self.payloads
            .lock()
            .expect("payload lock")
            .last()
            .cloned()
            .expect("payload captured")
    }
}

impl StreamHooks for Capture {
    fn on_payload<'a>(
        &'a self,
        payload: &'a mut Value,
        _: &'a Model,
    ) -> BoxFuture<'a, Result<(), StreamError>> {
        Box::pin(async move {
            self.payloads
                .lock()
                .expect("payload lock")
                .push(payload.clone());
            if self.fail_payload {
                Err(StreamError::new("payload captured"))
            } else {
                Ok(())
            }
        })
    }

    fn on_response<'a>(
        &'a self,
        response: &'a HttpResponseInfo,
        _: &'a Model,
    ) -> BoxFuture<'a, Result<(), StreamError>> {
        Box::pin(async move {
            self.responses
                .lock()
                .expect("response lock")
                .push(response.clone());
            Ok(())
        })
    }

    fn on_provider_stream_event<'a>(
        &'a self,
        event: &'a Value,
        _: &'a Model,
    ) -> BoxFuture<'a, Result<(), StreamError>> {
        Box::pin(async move {
            self.events.lock().expect("event lock").push(event.clone());
            Ok(())
        })
    }
}

#[derive(Clone, Copy)]
pub enum Adapter {
    Google,
    Vertex,
}

impl Adapter {
    pub const ALL: [Adapter; 2] = [Adapter::Google, Adapter::Vertex];

    pub fn name(self) -> &'static str {
        match self {
            Self::Google => "Google Generative AI",
            Self::Vertex => "Google Vertex",
        }
    }

    pub fn model(self, id: &str, extra: Value) -> Model {
        let mut props = match self {
            Self::Google => json!({
                "id": id, "api": "google-generative-ai", "provider": "google",
                "baseUrl": "https://generativelanguage.googleapis.com/v1beta",
            }),
            Self::Vertex => json!({
                "id": id, "api": "google-vertex", "provider": "google-vertex",
                "baseUrl": "https://{location}-aiplatform.googleapis.com",
            }),
        };
        props["reasoning"] = json!(true);
        for (key, value) in extra.as_object().into_iter().flatten() {
            props[key] = value.clone();
        }
        model(props)
    }

    pub fn stream(
        self,
        model: &Model,
        context: TranscriptContext,
        fetch: Option<Arc<dyn Fetch>>,
        hooks: Option<Arc<dyn StreamHooks>>,
    ) -> AssistantMessageEventStream {
        let model = Arc::new(model.clone());
        match self {
            Self::Google => {
                let mut options = GoogleOptions::default();
                options.stream.api_key = Some("test-api-key".into());
                options.stream.fetch = fetch;
                options.stream.hooks = hooks;
                google_generative_ai::stream(model, context, options)
            }
            Self::Vertex => {
                let mut options = GoogleVertexOptions {
                    project: Some("test-project".into()),
                    location: Some("us-central1".into()),
                    access_token: Some("test-token".into()),
                    ..Default::default()
                };
                options.stream.fetch = fetch;
                options.stream.hooks = hooks;
                google_vertex::stream(model, context, options)
            }
        }
    }

    pub fn stream_simple(
        self,
        model: &Model,
        context: TranscriptContext,
        mut options: SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        let model = Arc::new(model.clone());
        options.stream.api_key.get_or_insert_with(|| "test".into());
        match self {
            Self::Google => google_generative_ai::stream_simple(model, context, options),
            Self::Vertex => google_vertex::stream_simple(model, context, options),
        }
    }
}

pub fn chunk_response(chunks: impl IntoIterator<Item = Value>) -> Arc<Script> {
    let body = data_events(chunks);
    Script::constant(move || Reply::sse(body.clone()))
}
