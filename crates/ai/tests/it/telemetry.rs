use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use futures::StreamExt;
use pixy_ai::{
    auth::types::ProviderAuth,
    models::{
        ApiStreamOptions, CreateModelsOptions, CreateProviderOptions, LazyStreamObserver,
        ModelsRequestTransforms, ProviderApis, ProviderStreams, ai_telemetry_schema, create_models,
        create_provider, lazy_stream,
    },
    telemetry::{TelemetryInstruments, observe_model_request, observe_model_request_with_clock},
    types::{
        AnyModel, AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream,
        DeferredFetchOptions, DeferredHandle, Model, SharedAssistantMessage, SimpleStreamOptions,
        StopReason, StreamError, StreamOptions, TranscriptContext,
    },
};
use pixy_identity::{
    TELEMETRY_AI_BLOCK, TELEMETRY_AI_COST, TELEMETRY_AI_FIRST_CHUNK,
    TELEMETRY_AI_FIRST_CHUNK_DURATION, TELEMETRY_AI_POLL, TELEMETRY_AI_REQUEST,
    TELEMETRY_AI_REQUEST_DURATION, TELEMETRY_AI_TOKENS,
};
use pixy_telemetry::{
    AttributeValue, InMemoryTelemetryContext, SpanAttributes, SpanFailure, SpanHandle, SpanLink,
    SpanOptions, SpanStatus, TelemetryContext, TelemetryContextExt, TelemetryHandle,
    TelemetryMetrics, TelemetryPropagation, TelemetrySpan,
    memory::RecordedTelemetrySpan,
    metrics::{
        CounterHandle, HistogramHandle, HistogramOptions, InstrumentOptions, UpDownCounterHandle,
    },
};
use serde_json::{Value, json};

use crate::support::models::{AmbientAuth, chat_context, model_from};

fn model() -> Arc<Model> {
    model_from(json!({
        "id": "model",
        "name": "Model",
        "api": "telemetry-test",
        "provider": "test",
        "baseUrl": "https://example.test",
        "reasoning": true,
        "input": ["text"],
        "cost": {"input": 1, "output": 2, "cacheRead": 3, "cacheWrite": 4},
        "contextWindow": 1000,
        "maxTokens": 100,
    }))
}

fn handle() -> DeferredHandle {
    let model = model();
    DeferredHandle {
        provider: model.provider.clone(),
        model_id: model.id.clone(),
        api: model.api.clone(),
        id: "deferred-secret".into(),
        expires_at: None,
        poll_after_ms: None,
        data: None,
    }
}

fn message(stop: &str) -> AssistantMessage {
    serde_json::from_value(json!({
        "role": "assistant",
        "api": "telemetry-test",
        "provider": "test",
        "model": "model",
        "content": [
            {"type": "text", "text": "text-secret"},
            {"type": "thinking", "thinking": "thinking-secret"},
            {"type": "toolCall", "id": "call-secret", "name": "lookup", "arguments": {"value": "argument-secret"}},
        ],
        "usage": {
            "input": 11, "output": 22, "cacheRead": 33, "cacheWrite": 44, "totalTokens": 110,
            "cost": {"input": 0.1, "output": 0.2, "cacheRead": 0.3, "cacheWrite": 0.4, "total": 1},
        },
        "responseId": "response",
        "stopReason": stop,
        "timestamp": 0,
    }))
    .expect("message")
}

fn events(result: &SharedAssistantMessage) -> Vec<AssistantMessageEvent> {
    let (tool_call, stop) =
        result.read(|message| (message.content[2].clone(), message.stop_reason));
    let partial = result.clone();
    let mut list = vec![
        AssistantMessageEvent::Start {
            partial: partial.clone(),
        },
        AssistantMessageEvent::TextDelta {
            content_index: 0,
            delta: "text-secret".into(),
            partial: partial.clone(),
        },
        AssistantMessageEvent::TextEnd {
            content_index: 0,
            content: "text-secret".into(),
            partial: partial.clone(),
        },
        AssistantMessageEvent::ThinkingEnd {
            content_index: 1,
            content: "thinking-secret".into(),
            partial: partial.clone(),
        },
        AssistantMessageEvent::ToolCallDelta {
            content_index: 2,
            delta: "{\"value\":".into(),
            partial: partial.clone(),
        },
        AssistantMessageEvent::ToolCallDelta {
            content_index: 2,
            delta: "\"argument-secret\"}".into(),
            partial: partial.clone(),
        },
        AssistantMessageEvent::ToolCallEnd {
            content_index: 2,
            tool_call,
            partial,
        },
    ];
    list.push(match stop {
        StopReason::Error | StopReason::Aborted => AssistantMessageEvent::Error {
            reason: stop,
            error: result.clone(),
        },
        StopReason::Pending => AssistantMessageEvent::Done {
            reason: StopReason::Deferred,
            message: result.clone(),
        },
        _ => AssistantMessageEvent::Done {
            reason: stop,
            message: result.clone(),
        },
    });
    list
}

struct Scripted {
    result: SharedAssistantMessage,
}

impl Scripted {
    fn respond(&self) -> AssistantMessageEventStream {
        let (sender, stream) = AssistantMessageEventStream::channel();
        let list = events(&self.result);
        let last = list.len() - 1;
        for (index, event) in list.into_iter().enumerate() {
            if index == last {
                sender.finish(event, self.result.clone());
                break;
            }
            sender.push(event);
        }
        stream
    }
}

impl ProviderStreams for Scripted {
    fn stream(
        &self,
        _: Arc<Model>,
        _: TranscriptContext,
        _: ApiStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        Ok(self.respond())
    }

    fn stream_simple(
        &self,
        _: Arc<Model>,
        _: TranscriptContext,
        _: SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        Ok(self.respond())
    }

    fn fetch_deferred(
        &self,
        _: Arc<Model>,
        _: DeferredHandle,
        _: DeferredFetchOptions,
    ) -> Option<Result<AssistantMessageEventStream, StreamError>> {
        Some(Ok(self.respond()))
    }
}

fn setup(result: AssistantMessage) -> (Arc<pixy_ai::models::Models>, SharedAssistantMessage) {
    let shared = SharedAssistantMessage::new(result);
    let mut options = CreateProviderOptions::new(
        "test",
        ProviderAuth {
            api_key: Some(Arc::new(AmbientAuth)),
            oauth: None,
        },
    );
    options.models = vec![AnyModel::Chat(model())];
    options.api = Some(ProviderApis::Single(Arc::new(Scripted {
        result: shared.clone(),
    })));
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(create_provider(options).expect("provider"));
    (Arc::new(models), shared)
}

async fn settled(telemetry: &InMemoryTelemetryContext) {
    for _ in 0..400 {
        let spans = telemetry.get_spans();
        if !spans.is_empty() && spans.iter().all(|span| span.settled) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("spans did not settle");
}

fn text(value: &str) -> AttributeValue {
    AttributeValue::String(value.into())
}

fn num(value: f64) -> AttributeValue {
    AttributeValue::Number(value)
}

fn attrs(entries: &[(&str, AttributeValue)]) -> SpanAttributes {
    entries
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect()
}

async fn caller<T: Send + 'static, F, Fut>(telemetry: &InMemoryTelemetryContext, run: F) -> T
where
    F: FnOnce(SpanHandle) -> Fut,
    Fut: std::future::Future<Output = T> + Send + 'static,
{
    let outcome: Result<T, ()> = telemetry
        .start_span(SpanOptions::new("caller"), move |span| async move {
            Ok::<T, SpanFailure<()>>(run(span).await)
        })
        .await;
    outcome.expect("caller")
}

fn dump<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string(value).expect("json")
}

#[derive(Clone, Copy)]
enum StreamMethod {
    Stream,
    Simple,
    Deferred,
}

async fn observes_without_changing_events(method: StreamMethod) {
    let telemetry = InMemoryTelemetryContext::new();
    let (models, shared) = setup(message("stop"));
    let expected: Vec<Value> = events(&shared)
        .iter()
        .map(|event| serde_json::to_value(event).expect("event"))
        .collect();
    let received: Vec<Value> = caller(&telemetry, {
        let models = models.clone();
        move |span| async move {
            let stream = match method {
                StreamMethod::Deferred => models.stream_deferred(
                    model(),
                    handle(),
                    DeferredFetchOptions {
                        stream: StreamOptions {
                            telemetry: Some(span),
                            ..Default::default()
                        },
                        wait: None,
                    },
                    ModelsRequestTransforms::default(),
                ),
                StreamMethod::Simple => models.stream_simple(
                    model(),
                    chat_context(),
                    SimpleStreamOptions {
                        stream: StreamOptions {
                            telemetry: Some(span),
                            ..Default::default()
                        },
                        reasoning: Some(pixy_ai::types::ThinkingLevel::High),
                        ..Default::default()
                    },
                    ModelsRequestTransforms::default(),
                ),
                StreamMethod::Stream => {
                    let mut options = ApiStreamOptions::default();
                    options.stream.telemetry = Some(span);
                    options.api.insert("reasoning".into(), json!("high"));
                    models.stream(
                        model(),
                        chat_context(),
                        options,
                        ModelsRequestTransforms::default(),
                    )
                }
            };
            let mut stream = stream;
            let mut received = Vec::new();
            while let Some(event) = stream.next().await {
                received.push(serde_json::to_value(&event).expect("event"));
            }
            let result = stream.result().await.expect("result");
            assert!(result.read(|message| message.stop_reason == StopReason::Stop));
            received
        }
    })
    .await;
    assert_eq!(received, expected);
    settled(&telemetry).await;
    let spans = telemetry.get_spans();
    let (parent, span) = (&spans[0], &spans[1]);
    let deferred = matches!(method, StreamMethod::Deferred);
    assert_eq!(
        span.name,
        if deferred {
            TELEMETRY_AI_POLL
        } else {
            TELEMETRY_AI_REQUEST
        }
    );
    assert_eq!(span.parent_id, Some(parent.id as f64));
    let mut expected_attributes = attrs(&[
        ("provider", text("test")),
        ("api", text("telemetry-test")),
        ("model", text("model")),
    ]);
    if !deferred {
        expected_attributes.insert("reasoning".into(), text("high"));
    }
    for (key, value) in [
        ("stop", text("stop")),
        ("usage.input", num(11.0)),
        ("usage.output", num(22.0)),
        ("usage.cache_read", num(33.0)),
        ("usage.cache_write", num(44.0)),
        ("cost.total", num(1.0)),
        ("response.id", text("response")),
    ] {
        expected_attributes.insert(key.into(), value);
    }
    assert_eq!(span.attributes, expected_attributes);
    let block = |kind: &str, index: f64, chars: f64, tool: Option<&str>| {
        let mut attributes = attrs(&[
            ("type", text(kind)),
            ("index", num(index)),
            ("chars", num(chars)),
        ]);
        if let Some(tool) = tool {
            attributes.insert("tool".into(), text(tool));
        }
        (TELEMETRY_AI_BLOCK.to_owned(), attributes)
    };
    let recorded: Vec<(String, SpanAttributes)> = span
        .events
        .iter()
        .map(|event| (event.name.clone(), event.attributes.clone()))
        .collect();
    assert_eq!(
        recorded,
        vec![
            (TELEMETRY_AI_FIRST_CHUNK.to_owned(), SpanAttributes::new()),
            block("text", 0.0, 11.0, None),
            block("thinking", 1.0, 15.0, None),
            block("tool_call", 2.0, 27.0, Some("lookup")),
        ]
    );
    let serialized = dump(span);
    for secret in [
        "text-secret",
        "thinking-secret",
        "argument-secret",
        "call-secret",
        "deferred-secret",
    ] {
        assert!(!serialized.contains(secret), "{secret}");
    }
    let measurements = telemetry.get_metrics();
    assert_eq!(measurements.len(), 7);
    let counters: Vec<f64> = measurements
        .iter()
        .filter(|measurement| measurement.kind == pixy_telemetry::MetricKind::Counter)
        .map(|measurement| measurement.value)
        .collect();
    assert_eq!(counters, vec![11.0, 22.0, 33.0, 44.0, 1.0]);
    for measurement in &measurements {
        let mut keys: Vec<&str> = measurement.attributes.keys().map(String::as_str).collect();
        keys.sort_unstable();
        let expected: Vec<&str> = match measurement.name.as_str() {
            TELEMETRY_AI_TOKENS => vec!["kind", "model", "provider"],
            TELEMETRY_AI_REQUEST_DURATION => vec!["model", "provider", "stop"],
            _ => vec!["model", "provider"],
        };
        assert_eq!(keys, expected);
        if measurement.kind == pixy_telemetry::MetricKind::Histogram {
            assert_eq!(measurement.context.as_ref(), Some(&span.context));
        }
    }
}

#[tokio::test]
async fn observes_stream_without_changing_delivered_events_or_results() {
    observes_without_changing_events(StreamMethod::Stream).await;
}

#[tokio::test]
async fn observes_stream_simple_without_changing_delivered_events_or_results() {
    observes_without_changing_events(StreamMethod::Simple).await;
}

#[tokio::test]
async fn observes_stream_deferred_without_changing_delivered_events_or_results() {
    observes_without_changing_events(StreamMethod::Deferred).await;
}

async fn reports_status(reason: &str) {
    let telemetry = InMemoryTelemetryContext::new();
    let mut result = message(reason);
    result.error_message = Some("error-secret".into());
    let (models, _) = setup(result);
    caller(&telemetry, move |span| async move {
        models
            .complete_simple(
                model(),
                chat_context(),
                SimpleStreamOptions {
                    stream: StreamOptions {
                        telemetry: Some(span),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                ModelsRequestTransforms::default(),
            )
            .await
            .expect("result");
    })
    .await;
    settled(&telemetry).await;
    let span = telemetry.get_spans().remove(1);
    let expected = if reason == "error" {
        SpanStatus::Error {
            error: Some(pixy_telemetry::SpanError {
                name: "provider_error".into(),
                message: "error-secret".into(),
            }),
        }
    } else {
        SpanStatus::Ok
    };
    assert_eq!(span.status, expected);
    assert_eq!(span.attributes.get("stop"), Some(&text(reason)));
    assert!(!dump(&span.attributes).contains("error-secret"));
    assert!(!dump(&span.events).contains("error-secret"));
    if reason == "aborted" {
        assert!(!dump(&span).contains("error-secret"));
    }
}

#[tokio::test]
async fn reports_error_status_without_error_attributes_or_events() {
    reports_status("error").await;
}

#[tokio::test]
async fn reports_aborted_status_without_error_attributes_or_events() {
    reports_status("aborted").await;
}

async fn poll_error(missing: bool) -> RecordedTelemetrySpan {
    let telemetry = InMemoryTelemetryContext::new();
    let mut result = message("error");
    if !missing {
        result.error_message = Some(format!("{}discarded-tail", "x".repeat(500)));
    }
    let (models, _) = setup(result);
    caller(&telemetry, move |span| async move {
        models
            .fetch_deferred(
                model(),
                handle(),
                DeferredFetchOptions {
                    stream: StreamOptions {
                        telemetry: Some(span),
                        ..Default::default()
                    },
                    wait: None,
                },
                ModelsRequestTransforms::default(),
            )
            .await
            .expect("result");
    })
    .await;
    settled(&telemetry).await;
    telemetry.get_spans().remove(1)
}

async fn bounds_poll_error_messages(missing: bool) {
    let span = poll_error(missing).await;
    let expected = if missing {
        String::new()
    } else {
        "x".repeat(500)
    };
    assert_eq!(
        span.status,
        SpanStatus::Error {
            error: Some(pixy_telemetry::SpanError {
                name: "provider_error".into(),
                message: expected
            })
        }
    );
    assert!(!dump(&span).contains("discarded-tail"));
    assert!(!dump(&span.attributes).contains("xxx"));
    assert!(!dump(&span.events).contains("xxx"));
}

#[tokio::test]
async fn bounds_poll_error_messages_including_missing_messages_missing_false() {
    bounds_poll_error_messages(false).await;
}

#[tokio::test]
async fn bounds_poll_error_messages_including_missing_messages_missing_true() {
    bounds_poll_error_messages(true).await;
}

#[tokio::test]
async fn keeps_a_bounded_error_message_that_does_not_hold_the_providers_whole_message_alive() {
    let telemetry = InMemoryTelemetryContext::new();
    let mut result = message("error");
    result.error_message = Some(format!("{}tail", "x".repeat(4_000_000)));
    let (models, shared) = setup(result);
    caller(&telemetry, {
        let models = models.clone();
        move |span| async move {
            models
                .fetch_deferred(
                    model(),
                    handle(),
                    DeferredFetchOptions {
                        stream: StreamOptions {
                            telemetry: Some(span),
                            ..Default::default()
                        },
                        wait: None,
                    },
                    ModelsRequestTransforms::default(),
                )
                .await
                .expect("result");
        }
    })
    .await;
    settled(&telemetry).await;
    let span = telemetry.get_spans().remove(1);
    let SpanStatus::Error { error: Some(error) } = &span.status else {
        panic!("expected error status");
    };
    assert_eq!(error.message, "x".repeat(500));
    assert!(error.message.capacity() < 4096);
    drop((models, shared));
}

#[tokio::test]
async fn includes_setup_failures_and_omits_non_scalar_native_reasoning() {
    let telemetry = InMemoryTelemetryContext::new();
    let models = Arc::new(create_models(CreateModelsOptions::default()));
    let result = caller(&telemetry, move |span| async move {
        let mut options = ApiStreamOptions::default();
        options.stream.telemetry = Some(span);
        options
            .api
            .insert("reasoning".into(), json!({"effort": "native-secret"}));
        models
            .complete(
                model(),
                chat_context(),
                options,
                ModelsRequestTransforms::default(),
            )
            .await
            .expect("result")
    })
    .await;
    assert_eq!(
        result.read(|message| message.stop_reason),
        StopReason::Error
    );
    settled(&telemetry).await;
    let span = telemetry.get_spans().remove(1);
    assert!(!span.attributes.contains_key("reasoning"));
    assert_eq!(
        span.events
            .iter()
            .map(|event| (event.name.as_str(), event.attributes.len()))
            .collect::<Vec<_>>(),
        vec![(TELEMETRY_AI_FIRST_CHUNK, 0)]
    );
    assert_eq!(
        span.status,
        SpanStatus::Error {
            error: Some(pixy_telemetry::SpanError {
                name: "provider_error".into(),
                message: "Unknown provider: test".into()
            })
        }
    );
    assert!(!dump(&span.attributes).contains("Unknown provider"));
    assert!(!dump(&span).contains("native-secret"));
}

#[tokio::test]
async fn counts_interleaved_tool_deltas_independently_without_reading_arguments() {
    let telemetry = InMemoryTelemetryContext::new();
    let instruments = Arc::new(TelemetryInstruments::default());
    let result = SharedAssistantMessage::new(message("stop"));
    let tool_call = pixy_ai::types::AssistantContent::ToolCall(
        serde_json::from_value(
            json!({"type": "toolCall", "id": "call", "name": "lookup", "arguments": {}}),
        )
        .expect("tool call"),
    );
    caller(&telemetry, {
        let result = result.clone();
        move |span| async move {
            let observer = observe_model_request(&instruments, &model(), Some(&span), None, false);
            for (index, delta) in [(2usize, "ab"), (3, "123"), (2, "c")] {
                observer.on_event(&AssistantMessageEvent::ToolCallDelta {
                    content_index: index,
                    delta: delta.into(),
                    partial: result.clone(),
                });
            }
            for index in [3usize, 2, 4] {
                observer.on_event(&AssistantMessageEvent::ToolCallEnd {
                    content_index: index,
                    tool_call: tool_call.clone(),
                    partial: result.clone(),
                });
            }
            result.read(|message| observer.on_result(Some(message)));
        }
    })
    .await;
    settled(&telemetry).await;
    let span = telemetry.get_spans().remove(1);
    let blocks: Vec<SpanAttributes> = span
        .events
        .iter()
        .skip(1)
        .map(|event| event.attributes.clone())
        .collect();
    let expected = [(3.0, 3.0), (2.0, 3.0), (4.0, 0.0)].map(|(index, chars)| {
        attrs(&[
            ("type", text("tool_call")),
            ("index", num(index)),
            ("chars", num(chars)),
            ("tool", text("lookup")),
        ])
    });
    assert_eq!(blocks, expected.to_vec());
}

struct MetricsLess {
    inner: SpanHandle,
}

impl TelemetryContext for MetricsLess {
    fn begin_span(&self, options: SpanOptions) -> pixy_telemetry::SpanGuard {
        self.inner.begin_span(options)
    }
}

impl TelemetrySpan for MetricsLess {
    fn add_link(&self, link: SpanLink) {
        self.inner.add_link(link);
    }
    fn add_event(&self, name: &str, attributes: SpanAttributes) {
        self.inner.add_event(name, attributes);
    }
    fn set_attributes(&self, attributes: SpanAttributes) {
        self.inner.set_attributes(attributes);
    }
    fn set_status(&self, status: SpanStatus) {
        self.inner.set_status(status);
    }
}

#[tokio::test]
async fn supports_a_tracing_only_span_without_metric_capabilities() {
    let telemetry = InMemoryTelemetryContext::new();
    let (models, _) = setup(message("stop"));
    caller(&telemetry, move |span| async move {
        let tracing_only: SpanHandle =
            TelemetryHandle::Shared(Arc::new(MetricsLess { inner: span }));
        models
            .complete_simple(
                model(),
                chat_context(),
                SimpleStreamOptions {
                    stream: StreamOptions {
                        telemetry: Some(tracing_only),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                ModelsRequestTransforms::default(),
            )
            .await
            .expect("result");
    })
    .await;
    settled(&telemetry).await;
    assert_eq!(telemetry.get_spans().len(), 2);
    assert!(telemetry.get_metrics().is_empty());
}

#[tokio::test]
async fn defaults_to_no_op_telemetry() {
    let (models, _) = setup(message("stop"));
    let result = models
        .complete_simple(
            model(),
            chat_context(),
            SimpleStreamOptions::default(),
            ModelsRequestTransforms::default(),
        )
        .await
        .expect("result");
    assert_eq!(result.read(|message| message.stop_reason), StopReason::Stop);
    let schema = ai_telemetry_schema();
    assert!(schema.spans[TELEMETRY_AI_REQUEST].start_attributes["provider"].required);
}

#[tokio::test]
async fn records_low_cardinality_metrics_with_monotonic_durations() {
    let telemetry = InMemoryTelemetryContext::new();
    let clock = Arc::new(AtomicU64::new(100f64.to_bits()));
    let result = SharedAssistantMessage::new(message("stop"));
    caller(&telemetry, {
        let clock = clock.clone();
        let result = result.clone();
        move |span| async move {
            let reader = clock.clone();
            let observer = observe_model_request_with_clock(
                &TelemetryInstruments::default(),
                &model(),
                Some(&span),
                None,
                false,
                Arc::new(move || f64::from_bits(reader.load(Ordering::SeqCst))),
            );
            clock.store(125f64.to_bits(), Ordering::SeqCst);
            observer.on_event(&AssistantMessageEvent::Start {
                partial: result.clone(),
            });
            clock.store(175f64.to_bits(), Ordering::SeqCst);
            result.read(|message| observer.on_result(Some(message)));
        }
    })
    .await;
    settled(&telemetry).await;
    let metrics = telemetry.get_metrics();
    let summary: Vec<(String, f64, SpanAttributes, Option<String>)> = metrics
        .iter()
        .map(|metric| {
            (
                metric.name.clone(),
                metric.value,
                metric.attributes.clone(),
                metric.unit.clone(),
            )
        })
        .collect();
    let base = [("provider", text("test")), ("model", text("model"))];
    let with = |extra: (&str, AttributeValue)| {
        let mut all = attrs(&base);
        all.insert(extra.0.into(), extra.1);
        all
    };
    let mut expected = vec![
        (
            TELEMETRY_AI_FIRST_CHUNK_DURATION.to_owned(),
            25.0,
            attrs(&base),
            Some("ms".to_owned()),
        ),
        (
            TELEMETRY_AI_REQUEST_DURATION.to_owned(),
            75.0,
            with(("stop", text("stop"))),
            Some("ms".to_owned()),
        ),
    ];
    for (kind, value) in [
        ("input", 11.0),
        ("output", 22.0),
        ("cache_read", 33.0),
        ("cache_write", 44.0),
    ] {
        expected.push((
            TELEMETRY_AI_TOKENS.to_owned(),
            value,
            with(("kind", text(kind))),
            Some("token".to_owned()),
        ));
    }
    expected.push((
        TELEMETRY_AI_COST.to_owned(),
        1.0,
        attrs(&base),
        Some("USD".to_owned()),
    ));
    assert_eq!(summary, expected);
    assert!(
        metrics
            .iter()
            .take(2)
            .all(|metric| metric.context.is_some())
    );
}

async fn records_usage_only_when_final(reason: &str, counters: usize) {
    let telemetry = InMemoryTelemetryContext::new();
    let (models, _) = setup(message(reason));
    caller(&telemetry, move |span| async move {
        models
            .fetch_deferred(
                model(),
                handle(),
                DeferredFetchOptions {
                    stream: StreamOptions {
                        telemetry: Some(span),
                        ..Default::default()
                    },
                    wait: None,
                },
                ModelsRequestTransforms::default(),
            )
            .await
            .expect("result");
    })
    .await;
    settled(&telemetry).await;
    let count = telemetry
        .get_metrics()
        .iter()
        .filter(|metric| metric.kind == pixy_telemetry::MetricKind::Counter)
        .count();
    assert_eq!(count, counters);
}

#[tokio::test]
async fn records_usage_for_a_pending_poll_only_when_final() {
    records_usage_only_when_final("pending", 0).await;
}

#[tokio::test]
async fn records_usage_for_a_deferred_poll_only_when_final() {
    records_usage_only_when_final("deferred", 0).await;
}

#[tokio::test]
async fn records_usage_for_a_stop_poll_only_when_final() {
    records_usage_only_when_final("stop", 5).await;
}

#[tokio::test]
async fn records_usage_for_a_error_poll_only_when_final() {
    records_usage_only_when_final("error", 5).await;
}

struct CountingMetrics {
    inner: Mutex<Option<SpanHandle>>,
    histograms: Mutex<Vec<String>>,
    counters: Mutex<Vec<String>>,
}

impl CountingMetrics {
    fn real(&self) -> SpanHandle {
        self.inner.lock().expect("inner").clone().expect("span")
    }
}

impl TelemetryMetrics for CountingMetrics {
    fn counter(&self, name: &str, options: Option<&InstrumentOptions>) -> CounterHandle {
        self.counters
            .lock()
            .expect("counters")
            .push(name.to_owned());
        self.real()
            .metrics()
            .expect("metrics")
            .counter(name, options)
    }

    fn up_down_counter(
        &self,
        name: &str,
        options: Option<&InstrumentOptions>,
    ) -> UpDownCounterHandle {
        self.real()
            .metrics()
            .expect("metrics")
            .up_down_counter(name, options)
    }

    fn histogram(&self, name: &str, options: Option<&HistogramOptions>) -> HistogramHandle {
        self.histograms
            .lock()
            .expect("histograms")
            .push(name.to_owned());
        self.real()
            .metrics()
            .expect("metrics")
            .histogram(name, options)
    }
}

struct CountingSpan {
    inner: SpanHandle,
    metrics: Arc<CountingMetrics>,
}

impl TelemetryContext for CountingSpan {
    fn metrics(&self) -> Option<&dyn TelemetryMetrics> {
        Some(&*self.metrics)
    }
    fn propagation(&self) -> Option<&dyn TelemetryPropagation> {
        self.inner.propagation()
    }
    fn begin_span(&self, options: SpanOptions) -> pixy_telemetry::SpanGuard {
        self.inner.begin_span(options)
    }
}

impl TelemetrySpan for CountingSpan {
    fn add_link(&self, link: SpanLink) {
        self.inner.add_link(link);
    }
    fn add_event(&self, name: &str, attributes: SpanAttributes) {
        self.inner.add_event(name, attributes);
    }
    fn set_attributes(&self, attributes: SpanAttributes) {
        self.inner.set_attributes(attributes);
    }
    fn set_status(&self, status: SpanStatus) {
        self.inner.set_status(status);
    }
}

#[tokio::test]
async fn creates_instruments_once_per_metrics_object_across_root_and_child_requests() {
    let telemetry = InMemoryTelemetryContext::new();
    let metrics = Arc::new(CountingMetrics {
        inner: Mutex::new(None),
        histograms: Mutex::default(),
        counters: Mutex::default(),
    });
    let spans = Arc::new(Mutex::new(Vec::new()));
    let (models, _) = setup(message("stop"));
    for run in 0..3 {
        let models = models.clone();
        let metrics = metrics.clone();
        let spans = spans.clone();
        caller(&telemetry, move |span| async move {
            metrics
                .inner
                .lock()
                .expect("inner")
                .get_or_insert_with(|| span.clone());
            let counting: SpanHandle = TelemetryHandle::Shared(Arc::new(CountingSpan {
                inner: span,
                metrics,
            }));
            spans.lock().unwrap().push(counting.clone());
            let stream = StreamOptions {
                telemetry: Some(counting),
                ..Default::default()
            };
            match run {
                1 => {
                    models
                        .fetch_deferred(
                            model(),
                            handle(),
                            DeferredFetchOptions { stream, wait: None },
                            ModelsRequestTransforms::default(),
                        )
                        .await
                        .expect("result");
                }
                2 => {
                    let options = ApiStreamOptions {
                        stream,
                        ..Default::default()
                    };
                    models
                        .complete(
                            model(),
                            chat_context(),
                            options,
                            ModelsRequestTransforms::default(),
                        )
                        .await
                        .expect("result");
                }
                _ => {
                    models
                        .complete_simple(
                            model(),
                            chat_context(),
                            SimpleStreamOptions {
                                stream,
                                ..Default::default()
                            },
                            ModelsRequestTransforms::default(),
                        )
                        .await
                        .expect("result");
                }
            }
        })
        .await;
    }
    settled(&telemetry).await;
    assert_eq!(
        *metrics.histograms.lock().expect("histograms"),
        [
            TELEMETRY_AI_REQUEST_DURATION,
            TELEMETRY_AI_FIRST_CHUNK_DURATION
        ]
    );
    assert_eq!(
        *metrics.counters.lock().expect("counters"),
        [TELEMETRY_AI_TOKENS, TELEMETRY_AI_COST]
    );
    assert_eq!(telemetry.get_metrics().len(), 21);
}

#[tokio::test]
async fn expired_metrics_owner_invalidates_the_instrument_cache_entry() {
    use pixy_ai::telemetry::{TelemetryInstruments, observe_model_request};

    let telemetry = InMemoryTelemetryContext::new();
    let metrics = Arc::new(CountingMetrics {
        inner: Mutex::new(None),
        histograms: Mutex::default(),
        counters: Mutex::default(),
    });
    let cache = TelemetryInstruments::default();
    caller(&telemetry, |span| async move {
        *metrics.inner.lock().unwrap() = Some(span.clone());
        for _ in 0..2 {
            let owner = Arc::new(CountingSpan {
                inner: span.clone(),
                metrics: metrics.clone(),
            });
            let weak = Arc::downgrade(&owner);
            let owner = TelemetryHandle::Shared(owner as Arc<dyn TelemetrySpan>);
            let observer = observe_model_request(&cache, &model(), Some(&owner), None, false);
            observer.on_result(None);
            drop(owner);
            assert!(weak.upgrade().is_none());
        }
        assert_eq!(metrics.histograms.lock().unwrap().len(), 4);
        assert_eq!(metrics.counters.lock().unwrap().len(), 4);
    })
    .await;
}

type EventHook = Box<dyn Fn(&AssistantMessageEvent) + Send + Sync>;

#[derive(Default)]
struct Recorder {
    order: Arc<Mutex<Vec<String>>>,
    results: Arc<Mutex<Vec<Option<String>>>>,
    on_event: Option<EventHook>,
}

impl LazyStreamObserver for Recorder {
    fn on_event(&self, event: &AssistantMessageEvent) {
        if let Some(hook) = &self.on_event {
            hook(event);
        }
        self.order.lock().expect("order").push("event".into());
    }

    fn on_result(&self, result: Option<&AssistantMessage>) {
        self.order.lock().expect("order").push("result".into());
        self.results
            .lock()
            .expect("results")
            .push(result.map(|message| format!("{:?}", message.stop_reason)));
    }
}

fn done_event(result: &SharedAssistantMessage) -> AssistantMessageEvent {
    AssistantMessageEvent::Done {
        reason: StopReason::Stop,
        message: result.clone(),
    }
}

#[tokio::test]
async fn lazy_stream_observes_after_push_once_per_terminal_result() {
    let result = SharedAssistantMessage::new(message("stop"));
    let (sender, inner) = AssistantMessageEventStream::channel();
    sender.finish(done_event(&result), result.clone());
    let order = Arc::new(Mutex::new(Vec::<String>::new()));
    let slot: Arc<Mutex<Option<Arc<AssistantMessageEventStream>>>> = Arc::default();
    let hook_order = order.clone();
    let hook_slot = slot.clone();
    let recorder = Recorder {
        order: order.clone(),
        on_event: Some(Box::new(move |_| {
            let order = hook_order.clone();
            let slot = hook_slot.clone();
            tokio::spawn(async move {
                let stream = slot.lock().expect("slot").clone();
                if let Some(stream) = stream {
                    let _ = stream.result().await;
                    order.lock().expect("order").push("resolved".into());
                }
            });
        })),
        ..Default::default()
    };
    let observer = Arc::new(recorder);
    let stream = Arc::new(lazy_stream(
        model(),
        async move { Ok::<_, StreamError>(inner) },
        Some(observer.clone()),
        None,
    ));
    *slot.lock().expect("slot") = Some(stream.clone());
    stream.result().await.expect("result");
    for _ in 0..200 {
        if order.lock().expect("order").len() == 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(
        *order.lock().expect("order"),
        ["event", "resolved", "result"]
    );
    assert_eq!(observer.results.lock().expect("results").len(), 1);
}

#[tokio::test]
async fn lazy_stream_reports_a_terminal_result_from_an_iterable_without_a_result() {
    let result = SharedAssistantMessage::new(message("stop"));
    let (sender, inner) = AssistantMessageEventStream::channel();
    sender.push(done_event(&result));
    drop(sender);
    let observer = Arc::new(Recorder::default());
    let stream = lazy_stream(
        model(),
        async move { Ok::<_, StreamError>(inner) },
        Some(observer.clone()),
        None,
    );
    stream.result().await.expect("result");
    for _ in 0..200 {
        if !observer.results.lock().expect("results").is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(
        *observer.results.lock().expect("results"),
        [Some("Stop".to_owned())]
    );
}

#[tokio::test]
async fn lazy_stream_observes_a_result_only_source_once() {
    let result = SharedAssistantMessage::new(message("stop"));
    let (sender, inner) = AssistantMessageEventStream::channel();
    sender.end(result);
    let observer = Arc::new(Recorder::default());
    let stream = lazy_stream(
        model(),
        async move { Ok::<_, StreamError>(inner) },
        Some(observer.clone()),
        None,
    );
    stream.result().await.expect("result");
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(
        *observer.results.lock().expect("results"),
        [Some("Stop".to_owned())]
    );
}

#[tokio::test]
async fn lazy_stream_reports_setup_failure_events_and_the_result_once() {
    let observer = Arc::new(Recorder::default());
    let stream = lazy_stream(
        model(),
        async { Err::<AssistantMessageEventStream, _>(StreamError::new("setup-secret")) },
        Some(observer.clone()),
        None,
    );
    let result = stream.result().await.expect("result");
    assert_eq!(
        result
            .read(|message| message.error_message.clone())
            .as_deref(),
        Some("setup-secret")
    );
    assert_eq!(*observer.order.lock().expect("order"), ["event", "result"]);
    assert_eq!(
        *observer.results.lock().expect("results"),
        [Some("Error".to_owned())]
    );
}
