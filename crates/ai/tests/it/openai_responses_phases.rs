use std::sync::{Arc, Mutex};

use bytes::Bytes;
use futures::{FutureExt, StreamExt, future::BoxFuture, stream};
use pixy_ai::{
    api::openai_responses::{self, OpenAIResponsesOptions},
    types::{AssistantMessageEvent, StopReason, StreamError},
    utils::http::{Fetch, HttpHeaders, HttpRequest, HttpResponse, HttpResponseInfo},
};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::provider_support::model;

struct Gated {
    chunks: Mutex<Option<(Vec<String>, mpsc::UnboundedReceiver<()>)>>,
}

impl Fetch for Gated {
    fn fetch<'a>(
        &'a self,
        _request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        let (chunks, release) = self
            .chunks
            .lock()
            .expect("chunks")
            .take()
            .expect("one request");
        let body = stream::unfold(
            (chunks.into_iter().enumerate(), release),
            |(mut chunks, mut release)| async move {
                let (index, chunk) = chunks.next()?;
                if index > 0 {
                    release.recv().await?;
                }
                Some((Ok(Bytes::from(chunk)), (chunks, release)))
            },
        );
        async move {
            Ok(HttpResponse {
                info: HttpResponseInfo {
                    status: 200,
                    headers: HttpHeaders::from([(
                        "content-type".into(),
                        "text/event-stream".into(),
                    )]),
                },
                body: Some(Box::pin(body)),
            })
        }
        .boxed()
    }
}

fn events(phases: [&str; 2], terminal: &str) -> Vec<Value> {
    let mut events = vec![
        json!({"type": "response.output_item.added", "sequence_number": 0, "output_index": 0, "item": {
            "type": "message", "id": "msg_phase", "role": "assistant", "status": "in_progress",
            "content": [], "phase": phases[0]}}),
        json!({"type": "response.output_item.done", "sequence_number": 1, "output_index": 0, "item": {
            "type": "message", "id": "msg_phase", "role": "assistant", "status": "completed",
            "content": [{"type": "output_text", "text": "answer", "annotations": []}], "phase": phases[1]}}),
    ];
    events.push(if terminal == "incomplete" {
        json!({"type": "response.incomplete", "sequence_number": 2, "response": {
            "id": "resp_phase", "status": "incomplete", "incomplete_details": {"reason": "max_output_tokens"}}})
    } else {
        json!({"type": "response.completed", "sequence_number": 2,
            "response": {"id": "resp_phase", "status": "completed"}})
    });
    events
}

async fn observe(phases: [&str; 2], terminal: &str) -> (Vec<StopReason>, StopReason) {
    let chunks: Vec<String> = events(phases, terminal)
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect();
    let (release, receiver) = mpsc::unbounded_channel();
    let fetch = Arc::new(Gated {
        chunks: Mutex::new(Some((chunks, receiver))),
    });
    let model = Arc::new(model(json!({
        "id": "gpt-5-mini", "name": "GPT-5 Mini", "api": "openai-responses", "provider": "openai",
        "baseUrl": "https://api.openai.com/v1", "reasoning": true, "contextWindow": 400000, "maxTokens": 128000,
    })));
    let context = crate::provider_support::context(
        vec![crate::provider_support::message(
            json!({"role": "user", "content": "hi", "timestamp": 0}),
        )],
        vec![],
    );
    let mut options = OpenAIResponsesOptions::default();
    options.stream.api_key = Some("test".into());
    options.stream.fetch = Some(fetch);
    let mut stream = openai_responses::stream(model, context, options);
    let mut observed = Vec::new();
    let record = |event: &AssistantMessageEvent, observed: &mut Vec<StopReason>| {
        let partial = match event {
            AssistantMessageEvent::Start { partial }
            | AssistantMessageEvent::TextStart { partial, .. }
            | AssistantMessageEvent::TextDelta { partial, .. }
            | AssistantMessageEvent::TextEnd { partial, .. }
            | AssistantMessageEvent::ThinkingStart { partial, .. }
            | AssistantMessageEvent::ThinkingDelta { partial, .. }
            | AssistantMessageEvent::ThinkingEnd { partial, .. }
            | AssistantMessageEvent::ToolCallStart { partial, .. }
            | AssistantMessageEvent::ToolCallDelta { partial, .. } => partial,
            _ => return,
        };
        observed.push(partial.read(|message| message.stop_reason));
    };
    while let Some(event) = stream.next().await {
        if matches!(event, AssistantMessageEvent::Start { .. }) {
            continue;
        }
        record(&event, &mut observed);
        while let std::task::Poll::Ready(Some(extra)) = futures::poll!(stream.next()) {
            record(&extra, &mut observed);
        }
        let _ = release.send(());
    }
    let result = stream.result().await.expect("result");
    (observed, result.read(|message| message.stop_reason))
}

#[tokio::test]
async fn tracks_message_phases() {
    for (phases, expected) in [
        (
            ["commentary", "commentary"],
            [StopReason::Pending, StopReason::Pending],
        ),
        (
            ["final_answer", "final_answer"],
            [StopReason::Stop, StopReason::Stop],
        ),
        (
            ["commentary", "final_answer"],
            [StopReason::Pending, StopReason::Stop],
        ),
    ] {
        let (observed, last) = observe(phases, "completed").await;
        assert_eq!(observed, expected, "{phases:?}");
        assert_eq!(last, StopReason::Stop, "{phases:?}");
    }
}

#[tokio::test]
async fn replaces_a_provisional_final_answer_stop_with_an_incomplete_terminal_reason() {
    let (observed, last) = observe(["final_answer", "final_answer"], "incomplete").await;
    assert_eq!(observed, [StopReason::Stop, StopReason::Stop]);
    assert_eq!(last, StopReason::Length);
}
