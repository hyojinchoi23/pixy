use std::{fmt::Display, future::Future, sync::Arc};

use futures::StreamExt;
use serde_json::Map;
use tokio_util::sync::CancellationToken;

use crate::{
    types::{
        AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream, Model,
        SharedAssistantMessage, StopReason, Usage,
    },
    utils::event_stream::now_ms,
};

pub trait LazyStreamObserver: Send + Sync {
    fn on_event(&self, _event: &AssistantMessageEvent) {}
    fn on_result(&self, _result: Option<&AssistantMessage>) {}
}

pub(crate) fn setup_error_message(
    model: &Model,
    error: &impl Display,
    timestamp: i64,
    stop_reason: StopReason,
) -> AssistantMessage {
    AssistantMessage {
        content: Vec::new(),
        api: model.api.clone(),
        provider: model.provider.clone(),
        model: model.id.clone(),
        usage: Usage::default(),
        stop_reason,
        timestamp,
        response_model: None,
        response_id: None,
        raw_stop_reason: None,
        error_message: Some(error.to_string()),
        duration_ms: None,
        metadata: Map::new(),
    }
}

pub fn lazy_stream<E, F>(
    model: Arc<Model>,
    setup: F,
    observer: Option<Arc<dyn LazyStreamObserver>>,
    signal: Option<CancellationToken>,
) -> AssistantMessageEventStream
where
    E: Display + Send + 'static,
    F: Future<Output = Result<AssistantMessageEventStream, E>> + Send + 'static,
{
    let started_at = now_ms();
    let (sender, stream) = AssistantMessageEventStream::channel();
    tokio::spawn(async move {
        match setup.await {
            Ok(mut inner) => {
                let mut result: Option<SharedAssistantMessage> = None;
                while let Some(event) = inner.next().await {
                    match &event {
                        AssistantMessageEvent::Done { message, .. } => {
                            result = Some(message.clone());
                        }
                        AssistantMessageEvent::Error { error, .. } => result = Some(error.clone()),
                        _ => {}
                    }
                    if let Some(observer) = &observer {
                        observer.on_event(&event);
                    }
                    sender.push(event);
                }
                if let Ok(settled) = inner.result().await {
                    result = Some(settled);
                }
                let result = result.unwrap_or_else(|| {
                    SharedAssistantMessage::new(setup_error_message(
                        &model,
                        &"Assistant event stream ended without a result",
                        started_at,
                        StopReason::Error,
                    ))
                });
                if let Some(observer) = &observer {
                    result.read(|message| observer.on_result(Some(message)));
                }
                sender.end(result);
            }
            Err(error) => {
                let reason = if signal.as_ref().is_some_and(CancellationToken::is_cancelled) {
                    StopReason::Aborted
                } else {
                    StopReason::Error
                };
                let message = SharedAssistantMessage::new(setup_error_message(
                    &model, &error, started_at, reason,
                ));
                let event = AssistantMessageEvent::Error {
                    reason,
                    error: message.clone(),
                };
                if let Some(observer) = &observer {
                    observer.on_event(&event);
                    message.read(|message| observer.on_result(Some(message)));
                }
                sender.finish(event, message);
            }
        }
    });
    stream
}
