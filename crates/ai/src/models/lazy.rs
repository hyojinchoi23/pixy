use std::{fmt::Display, future::Future, sync::Arc};

use futures::future::BoxFuture;

use futures::StreamExt;
use serde_json::Map;
use tokio_util::sync::CancellationToken;

use crate::{
    models::provider::{ApiStreamOptions, ProviderStreams},
    types::{
        AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream,
        DeferredCancelOptions, DeferredFetchOptions, DeferredHandle, Model, SharedAssistantMessage,
        SimpleStreamOptions, StopReason, StreamError, TranscriptContext, Usage,
    },
    utils::event_stream::now_ms,
};

pub trait LazyStreamObserver: Send + Sync {
    fn on_event(&self, _event: &AssistantMessageEvent) {}
    fn on_result(&self, _result: Option<&AssistantMessage>) {}
}

fn setup_error_message(
    model: &Model,
    error: StreamError,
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
        error_message: Some(error.message),
        error_info: error.error_info,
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
    lazy_stream_with_error(model, setup, observer, signal, |error| {
        StreamError::new(error.to_string())
    })
}

pub(super) fn lazy_stream_with_error<E, F>(
    model: Arc<Model>,
    setup: F,
    observer: Option<Arc<dyn LazyStreamObserver>>,
    signal: Option<CancellationToken>,
    into_stream_error: impl FnOnce(E) -> StreamError + Send + 'static,
) -> AssistantMessageEventStream
where
    E: Send + 'static,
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
                        StreamError::new("Assistant event stream ended without a result"),
                        started_at,
                        StopReason::Error,
                    ))
                });
                sender.end(result.clone());
                if let Some(observer) = &observer {
                    tokio::task::yield_now().await;
                    result.read(|message| observer.on_result(Some(message)));
                }
            }
            Err(error) => {
                let reason = if signal.as_ref().is_some_and(CancellationToken::is_cancelled) {
                    StopReason::Aborted
                } else {
                    StopReason::Error
                };
                let message = SharedAssistantMessage::new(setup_error_message(
                    &model,
                    into_stream_error(error),
                    started_at,
                    reason,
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

pub type LazyApiLoad = Arc<
    dyn Fn() -> BoxFuture<'static, Result<Arc<dyn ProviderStreams>, StreamError>> + Send + Sync,
>;

#[derive(Clone, Copy, Debug, Default)]
pub struct LazyApiCapabilities {
    pub fetch_deferred: bool,
    pub cancel_deferred: bool,
}

pub struct LazyApi {
    load: LazyApiLoad,
    capabilities: LazyApiCapabilities,
}

pub fn lazy_api(load: LazyApiLoad, capabilities: LazyApiCapabilities) -> LazyApi {
    LazyApi { load, capabilities }
}

impl ProviderStreams for LazyApi {
    fn stream(
        &self,
        model: Arc<Model>,
        context: TranscriptContext,
        options: ApiStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        let load = self.load.clone();
        let signal = options.stream.signal.clone();
        let target = model.clone();
        Ok(lazy_stream(
            model,
            async move { load().await?.stream(target, context, options) },
            None,
            signal,
        ))
    }

    fn stream_simple(
        &self,
        model: Arc<Model>,
        context: TranscriptContext,
        options: SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        let load = self.load.clone();
        let signal = options.stream.signal.clone();
        let target = model.clone();
        Ok(lazy_stream(
            model,
            async move { load().await?.stream_simple(target, context, options) },
            None,
            signal,
        ))
    }

    fn fetch_deferred(
        &self,
        model: Arc<Model>,
        handle: DeferredHandle,
        options: DeferredFetchOptions,
    ) -> Option<Result<AssistantMessageEventStream, StreamError>> {
        if !self.capabilities.fetch_deferred {
            return None;
        }
        let load = self.load.clone();
        let signal = options.stream.signal.clone();
        let target = model.clone();
        Some(Ok(lazy_stream(
            model,
            async move {
                load()
                    .await?
                    .fetch_deferred(target, handle, options)
                    .unwrap_or_else(|| {
                        Err(StreamError::new("API does not support deferred responses"))
                    })
            },
            None,
            signal,
        )))
    }

    fn cancel_deferred(
        &self,
        model: Arc<Model>,
        handle: DeferredHandle,
        options: DeferredCancelOptions,
    ) -> Option<BoxFuture<'static, Result<(), StreamError>>> {
        if !self.capabilities.cancel_deferred {
            return None;
        }
        let load = self.load.clone();
        Some(Box::pin(async move {
            match load().await?.cancel_deferred(model, handle, options) {
                Some(cancel) => cancel.await,
                None => Err(StreamError::new("API cannot cancel deferred responses")),
            }
        }))
    }
}
