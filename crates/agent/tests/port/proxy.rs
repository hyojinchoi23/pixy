use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use bytes::Bytes;
use futures::{StreamExt, future::BoxFuture, stream};
use pixy_agent::{ProxyStreamOptions, stream_proxy};
use pixy_ai::{
    types::{
        AssistantMessageEvent, AssistantMessageEventStream, StopReason, StreamError,
        TranscriptContext, Usage,
    },
    utils::http::{Fetch, HttpRequest, HttpResponse, HttpResponseInfo},
};
use serde_json::{Value, json};

use super::support::*;

struct MockFetch {
    chunks: Vec<Bytes>,
    requests: Arc<Mutex<Vec<HttpRequest>>>,
}

impl Fetch for MockFetch {
    fn fetch<'a>(
        &'a self,
        request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        lock(&self.requests).push(request.clone());
        let body = Box::pin(stream::iter(self.chunks.clone().into_iter().map(Ok)));
        Box::pin(async move {
            Ok(HttpResponse {
                info: HttpResponseInfo {
                    status: 200,
                    headers: Default::default(),
                },
                body: Some(body),
            })
        })
    }
}

fn proxy(chunks: Vec<Bytes>) -> (AssistantMessageEventStream, Arc<Mutex<Vec<HttpRequest>>>) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let mut options = ProxyStreamOptions {
        proxy_url: "https://proxy.example.com".into(),
        auth_token: "test-token".into(),
        ..Default::default()
    };
    options.options.stream.fetch = Some(Arc::new(MockFetch {
        chunks,
        requests: requests.clone(),
    }));
    let stream = stream_proxy(
        model_named("gpt-5.4"),
        TranscriptContext::default(),
        options,
    );
    (stream, requests)
}

fn proxy_start() -> Value {
    json!({"type":"start"})
}

fn done(reason: &str) -> Value {
    json!({"type":"done","reason":reason,"usage":Usage::default()})
}

fn wire(events: &[Value]) -> String {
    events
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect()
}

#[tokio::test]
async fn retains_tool_call_metadata_from_toolcall_end() {
    let tool_call = json!({
        "type":"toolCall","id":"call_test|fc_test","name":"lookup","arguments":{"value":"hello"},
        "namespace":"dynamic_tools",
    });
    let events = [
        proxy_start(),
        json!({"type":"toolcall_start","contentIndex":0,"id":"call_test|fc_test","toolName":"lookup"}),
        json!({"type":"toolcall_delta","contentIndex":0,"delta":"{\"value\":\"hello\"}"}),
        json!({"type":"toolcall_end","contentIndex":0,"toolCall":tool_call}),
        done("toolUse"),
    ];
    let (mut stream, requests) = proxy(vec![Bytes::from(wire(&events))]);
    let mut end = None;
    while let Some(event) = stream.next().await {
        if let AssistantMessageEvent::ToolCallEnd { tool_call, .. } = event {
            end = Some(json!(tool_call));
        }
    }
    assert_eq!(end.unwrap(), tool_call);
    assert_eq!(
        json!(stream.result().await.unwrap())["content"][0],
        tool_call
    );
    let requests = lock(&requests);
    assert_eq!(requests[0].url, "https://proxy.example.com/api/stream");
    assert_eq!(requests[0].headers["Authorization"], "Bearer test-token");
    assert_eq!(requests[0].body["options"], json!({}));
}

#[tokio::test]
async fn processes_terminal_event_without_newline() {
    let mut event = done("stop");
    event["providerThinkingLevel"] = json!("high");
    let chunks = vec![
        Bytes::from(wire(&[proxy_start()])),
        Bytes::from(format!("data: {event}")),
    ];
    let (mut stream, _) = proxy(chunks);
    assert!(matches!(
        stream.next().await,
        Some(AssistantMessageEvent::Start { .. })
    ));
    assert!(matches!(
        stream.next().await,
        Some(AssistantMessageEvent::Done {
            reason: StopReason::Stop,
            ..
        })
    ));
    assert!(stream.next().await.is_none());
    let result = json!(stream.result().await.unwrap());
    assert_eq!(result["stopReason"], "stop");
    assert_eq!(result["providerThinkingLevel"], "high");
}

#[tokio::test]
async fn eof_without_terminal_event_returns_error() {
    let (mut stream, _) = proxy(vec![Bytes::from(wire(&[proxy_start()]))]);
    assert!(matches!(
        stream.next().await,
        Some(AssistantMessageEvent::Start { .. })
    ));
    assert!(matches!(
        stream.next().await,
        Some(AssistantMessageEvent::Error {
            reason: StopReason::Error,
            ..
        })
    ));
    assert!(stream.next().await.is_none());
    let result = json!(
        tokio::time::timeout(Duration::from_secs(1), stream.result())
            .await
            .unwrap()
            .unwrap()
    );
    assert_eq!(result["stopReason"], "error");
    assert_eq!(
        result["errorMessage"],
        "Connection closed by proxy server before the response completed"
    );
}

#[tokio::test]
async fn partial_arguments_grow_without_raw_text_or_reparsing() {
    let content = "line \"quoted\" \\ end\n".repeat(20_000);
    let args = json!({"path":"a.ts","content":content});
    let encoded = args.to_string();
    let mut events = vec![
        proxy_start(),
        json!({"type":"toolcall_start","contentIndex":0,"id":"call_1","toolName":"write"}),
    ];
    events.extend(encoded.as_bytes().chunks(32).map(|delta| {
        json!({"type":"toolcall_delta","contentIndex":0,"delta":std::str::from_utf8(delta).unwrap()})
    }));
    let tool_call = json!({"type":"toolCall","id":"call_1","name":"write","arguments":args});
    events.push(json!({"type":"toolcall_end","contentIndex":0,"toolCall":tool_call}));
    events.push(done("toolUse"));
    let body = wire(&events);
    let chunks = body
        .as_bytes()
        .chunks(4096)
        .map(Bytes::copy_from_slice)
        .collect();
    let started = Instant::now();
    let (mut stream, _) = proxy(chunks);
    let mut shown = 0;
    let mut deltas = 0usize;
    while let Some(event) = stream.next().await {
        if let AssistantMessageEvent::ToolCallDelta { partial, .. } = event {
            partial.read(|message| {
                let pixy_ai::types::AssistantContent::ToolCall(call) = &message.content[0] else {
                    panic!("expected tool-call block")
                };
                assert!(
                    call.namespace.is_none()
                        && call.thought_signature.is_none()
                        && call.arguments_error.is_none()
                );
                if let Some(text) = call.arguments["content"].as_str() {
                    if deltas.is_multiple_of(500) {
                        assert!(content.starts_with(text));
                    }
                    assert!(text.len() >= shown);
                    shown = text.len();
                    deltas += 1;
                }
            });
        }
    }
    assert!(shown > content.len() - 64);
    assert!(deltas > 500);
    let result = json!(stream.result().await.unwrap());
    assert_eq!(result["content"], json!([tool_call]));
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn incremental_argument_preview_handles_split_surrogates_and_nested_arrays() {
    let mut args = pixy_ai::utils::ToolCallArgumentsPreview::default();
    let mut preview = json!({});
    args.append_to(r#"{"nested":[{"text":"prefix \uD83D"#, &mut preview);
    assert_eq!(preview["nested"][0]["text"], "prefix �");
    args.append_to(r#"\uDE00 β"#, &mut preview);
    assert_eq!(preview["nested"][0]["text"], "prefix 😀 β");
    args.append_to(r#""}, "#, &mut preview);
    assert_eq!(preview["nested"][0]["text"], "prefix 😀 β");
    args.append_to(r#"{"text":"two"#, &mut preview);
    args.append_to(r#"nd"#, &mut preview);
    assert_eq!(
        preview,
        json!({"nested":[{"text":"prefix 😀 β"},{"text":"twond"}]})
    );
    args.append_to(r#""}]}"#, &mut preview);
    assert_eq!(
        preview,
        json!({"nested":[{"text":"prefix 😀 β"},{"text":"twond"}]})
    );
}
