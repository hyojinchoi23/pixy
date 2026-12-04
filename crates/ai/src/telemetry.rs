use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock, Weak},
    time::Instant,
};

use indexmap::IndexMap;
use pixy_identity::{
    TELEMETRY_AI_BLOCK, TELEMETRY_AI_COST, TELEMETRY_AI_FIRST_CHUNK,
    TELEMETRY_AI_FIRST_CHUNK_DURATION, TELEMETRY_AI_POLL, TELEMETRY_AI_REQUEST,
    TELEMETRY_AI_REQUEST_DURATION, TELEMETRY_AI_TOKENS,
};
use pixy_telemetry::{
    AttributeValue, MetricKind, NOOP_TELEMETRY_CONTEXT, NOOP_TELEMETRY_METRICS, SpanAttributes,
    SpanError, SpanFailure, SpanHandle, SpanStatus, TelemetryAttributeDefinition,
    TelemetryAttributeMetadata, TelemetryAttributeType, TelemetryCardinality, TelemetryContext,
    TelemetryDefaultStatus, TelemetryEventDefinition, TelemetryHandle, TelemetryMetricDefinition,
    TelemetryMetrics, TelemetryParentDefinition, TelemetrySchemaDefinition, TelemetrySpan,
    TelemetrySpanDefinition, TelemetryStartAttributeDefinition, TelemetryStatusDefinition,
    create_typed_metrics, create_typed_span_starter,
    metrics::{CounterHandle, HistogramHandle},
};
use tokio::sync::oneshot;

use crate::{
    models::LazyStreamObserver,
    types::{AssistantContent, AssistantMessage, AssistantMessageEvent, Model, StopReason},
    utils::text::owned_slice,
};

pub const ERROR_MESSAGE_LIMIT: usize = 500;
const INSTRUMENT_CACHE_LIMIT: usize = 16;

fn metadata(
    description: &str,
    cardinality: Option<TelemetryCardinality>,
) -> TelemetryAttributeMetadata {
    TelemetryAttributeMetadata {
        description: description.into(),
        sensitive: None,
        cardinality,
    }
}

fn string_type(values: Option<&[&str]>) -> TelemetryAttributeType {
    TelemetryAttributeType::String {
        values: values.map(|values| values.iter().map(|value| (*value).to_owned()).collect()),
        examples: None,
    }
}

fn number_type() -> TelemetryAttributeType {
    TelemetryAttributeType::Number {
        values: None,
        examples: None,
    }
}

fn definition(
    description: &str,
    attribute_type: TelemetryAttributeType,
    cardinality: Option<TelemetryCardinality>,
) -> TelemetryAttributeDefinition {
    TelemetryAttributeDefinition {
        metadata: metadata(description, cardinality),
        attribute_type,
    }
}

fn start(
    description: &str,
    attribute_type: TelemetryAttributeType,
    required: bool,
) -> TelemetryStartAttributeDefinition {
    TelemetryStartAttributeDefinition {
        definition: definition(description, attribute_type, None),
        required,
    }
}

const STOP_VALUES: [&str; 7] = [
    "pending", "stop", "length", "toolUse", "error", "aborted", "deferred",
];

fn stop_definition() -> TelemetryAttributeDefinition {
    definition(
        "Normalized stop reason.",
        string_type(Some(&STOP_VALUES)),
        None,
    )
}

fn provider_attribute() -> TelemetryStartAttributeDefinition {
    start("Provider identifier.", string_type(None), true)
}

fn model_attribute() -> TelemetryStartAttributeDefinition {
    start("Requested model identifier.", string_type(None), true)
}

fn request_span(description: &str) -> TelemetrySpanDefinition {
    let mut start_attributes = IndexMap::new();
    start_attributes.insert("provider".to_owned(), provider_attribute());
    start_attributes.insert(
        "api".to_owned(),
        start("API identifier.", string_type(None), true),
    );
    start_attributes.insert("model".to_owned(), model_attribute());
    start_attributes.insert(
        "reasoning".to_owned(),
        start(
            "Scalar requested reasoning level.",
            string_type(None),
            false,
        ),
    );
    let mut end_attributes = IndexMap::new();
    end_attributes.insert("stop".to_owned(), stop_definition());
    for (name, text) in [
        ("usage.input", "Uncached input tokens."),
        ("usage.output", "Output tokens."),
        ("usage.cache_read", "Cache-read tokens."),
        ("usage.cache_write", "Cache-write tokens."),
        ("cost.total", "Total request cost in USD."),
    ] {
        end_attributes.insert(name.to_owned(), definition(text, number_type(), None));
    }
    end_attributes.insert(
        "response.id".to_owned(),
        definition(
            "Provider response identifier.",
            string_type(None),
            Some(TelemetryCardinality::High),
        ),
    );
    let mut events = IndexMap::new();
    events.insert(
        TELEMETRY_AI_FIRST_CHUNK.to_owned(),
        TelemetryEventDefinition {
            description: "First normalized stream event delivered.".into(),
            attributes: IndexMap::new(),
        },
    );
    let mut block = IndexMap::new();
    block.insert(
        "type".to_owned(),
        start(
            "Block kind.",
            string_type(Some(&["text", "thinking", "tool_call"])),
            true,
        ),
    );
    block.insert(
        "index".to_owned(),
        start("Content block index.", number_type(), true),
    );
    block.insert(
        "chars".to_owned(),
        start("UTF-16 character count.", number_type(), true),
    );
    block.insert(
        "tool".to_owned(),
        start(
            "Tool name, for tool-call blocks only.",
            string_type(None),
            false,
        ),
    );
    events.insert(
        TELEMETRY_AI_BLOCK.to_owned(),
        TelemetryEventDefinition {
            description: "A completed content block; content is never recorded.".into(),
            attributes: block,
        },
    );
    TelemetrySpanDefinition {
        description: description.into(),
        parents: TelemetryParentDefinition::Any,
        start_attributes,
        end_attributes,
        events: Some(events),
        status: TelemetryStatusDefinition {
            default: TelemetryDefaultStatus::Ok,
            error_when: "Stop reason is error: provider_error with at most 500 error-message characters. Aborted stays ok.".into(),
        },
    }
}

fn metric(
    kind: MetricKind,
    description: &str,
    unit: &str,
    attributes: IndexMap<String, TelemetryStartAttributeDefinition>,
) -> TelemetryMetricDefinition {
    TelemetryMetricDefinition {
        kind,
        description: description.into(),
        unit: Some(unit.into()),
        attributes,
        boundaries: None,
    }
}

fn provider_model() -> IndexMap<String, TelemetryStartAttributeDefinition> {
    let mut attributes = IndexMap::new();
    attributes.insert("provider".to_owned(), provider_attribute());
    attributes.insert("model".to_owned(), model_attribute());
    attributes
}

pub fn ai_telemetry_schema() -> TelemetrySchemaDefinition {
    let mut spans = IndexMap::new();
    spans.insert(
        TELEMETRY_AI_REQUEST.to_owned(),
        request_span("One logical model request, including authentication and provider setup."),
    );
    spans.insert(
        TELEMETRY_AI_POLL.to_owned(),
        request_span("One deferred-response poll, not the deferred request's lifetime."),
    );
    let mut metrics = IndexMap::new();
    let mut duration = provider_model();
    duration.insert(
        "stop".to_owned(),
        TelemetryStartAttributeDefinition {
            definition: stop_definition(),
            required: true,
        },
    );
    metrics.insert(
        TELEMETRY_AI_REQUEST_DURATION.to_owned(),
        metric(
            MetricKind::Histogram,
            "Logical request or poll duration.",
            "ms",
            duration,
        ),
    );
    metrics.insert(
        TELEMETRY_AI_FIRST_CHUNK_DURATION.to_owned(),
        metric(
            MetricKind::Histogram,
            "Time to the first normalized stream event.",
            "ms",
            provider_model(),
        ),
    );
    let mut tokens = provider_model();
    tokens.insert(
        "kind".to_owned(),
        start(
            "Token usage category.",
            string_type(Some(&["input", "output", "cache_read", "cache_write"])),
            true,
        ),
    );
    metrics.insert(
        TELEMETRY_AI_TOKENS.to_owned(),
        metric(
            MetricKind::Counter,
            "Reported model token usage; pending and deferred polls are excluded.",
            "token",
            tokens,
        ),
    );
    metrics.insert(
        TELEMETRY_AI_COST.to_owned(),
        metric(
            MetricKind::Counter,
            "Reported model cost; pending and deferred polls are excluded.",
            "USD",
            provider_model(),
        ),
    );
    TelemetrySchemaDefinition {
        version: 1.0,
        spans,
        metrics: Some(metrics),
    }
}

struct Instruments {
    request_duration: HistogramHandle,
    first_chunk_duration: HistogramHandle,
    tokens: CounterHandle,
    cost: CounterHandle,
}

fn create_instruments(adapter: &dyn TelemetryMetrics) -> Instruments {
    let schemas = [ai_telemetry_schema()];
    let metrics = create_typed_metrics(adapter, &schemas);
    Instruments {
        request_duration: metrics.histogram(TELEMETRY_AI_REQUEST_DURATION),
        first_chunk_duration: metrics.histogram(TELEMETRY_AI_FIRST_CHUNK_DURATION),
        tokens: metrics.counter(TELEMETRY_AI_TOKENS),
        cost: metrics.counter(TELEMETRY_AI_COST),
    }
}

enum MetricsOwner {
    Shared(Weak<dyn TelemetrySpan>),
    Static(&'static dyn TelemetrySpan),
}

impl MetricsOwner {
    fn new(span: &SpanHandle) -> Self {
        match span {
            TelemetryHandle::Shared(span) => Self::Shared(Arc::downgrade(span)),
            TelemetryHandle::Static(span) => Self::Static(*span),
        }
    }

    fn upgrade(&self) -> Option<SpanHandle> {
        match self {
            Self::Shared(span) => span.upgrade().map(TelemetryHandle::Shared),
            Self::Static(span) => Some(TelemetryHandle::Static(*span)),
        }
    }
}

struct CachedInstruments {
    owner: MetricsOwner,
    adapter_address: usize,
    instruments: Arc<Instruments>,
}

fn adapter_address(adapter: &dyn TelemetryMetrics) -> usize {
    std::ptr::from_ref(adapter).cast::<()>().addr()
}

#[derive(Default)]
pub struct TelemetryInstruments {
    cache: Mutex<Vec<CachedInstruments>>,
    noop: OnceLock<Arc<Instruments>>,
}

impl TelemetryInstruments {
    fn get(&self, span: Option<&SpanHandle>) -> Arc<Instruments> {
        let Some((span, adapter)) =
            span.and_then(|span| span.metrics().map(|metrics| (span, metrics)))
        else {
            return self
                .noop
                .get_or_init(|| Arc::new(create_instruments(&NOOP_TELEMETRY_METRICS)))
                .clone();
        };
        let address = adapter_address(adapter);
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut found = None;
        cache.retain(|entry| {
            let Some(owner) = entry.owner.upgrade() else {
                return false;
            };
            let Some(cached) = owner
                .metrics()
                .filter(|cached| adapter_address(*cached) == entry.adapter_address)
            else {
                return false;
            };
            if address == entry.adapter_address && std::ptr::eq(cached, adapter) {
                found = Some(entry.instruments.clone());
            }
            true
        });
        if let Some(found) = found {
            return found;
        }
        let created = Arc::new(create_instruments(adapter));
        if cache.len() >= INSTRUMENT_CACHE_LIMIT {
            cache.remove(0);
        }
        cache.push(CachedInstruments {
            owner: MetricsOwner::new(span),
            adapter_address: address,
            instruments: created.clone(),
        });
        created
    }
}

pub type MonotonicClock = Arc<dyn Fn() -> f64 + Send + Sync>;

pub fn system_monotonic_clock() -> MonotonicClock {
    let origin = Instant::now();
    Arc::new(move || origin.elapsed().as_secs_f64() * 1000.0)
}

struct Active {
    span: Option<SpanHandle>,
    first: bool,
    tool_chars: HashMap<usize, usize>,
    finish: Option<oneshot::Sender<()>>,
}

struct ModelRequestObserver {
    instruments: Arc<Instruments>,
    provider: String,
    model: String,
    poll: bool,
    started: f64,
    clock: MonotonicClock,
    active: Mutex<Active>,
}

fn text(value: &str) -> AttributeValue {
    AttributeValue::String(value.to_owned())
}

fn number(value: impl Into<f64>) -> AttributeValue {
    AttributeValue::Number(value.into())
}

fn base_attributes(provider: &str, model: &str) -> SpanAttributes {
    let mut attributes = SpanAttributes::new();
    attributes.insert("provider".into(), text(provider));
    attributes.insert("model".into(), text(model));
    attributes
}

fn stop_name(reason: StopReason) -> &'static str {
    match reason {
        StopReason::Stop => "stop",
        StopReason::Length => "length",
        StopReason::ToolUse => "toolUse",
        StopReason::Error => "error",
        StopReason::Aborted => "aborted",
        StopReason::Pending => "pending",
        StopReason::Deferred => "deferred",
    }
}

fn utf16_len(value: &str) -> usize {
    value.encode_utf16().count()
}

impl ModelRequestObserver {
    fn attributes(&self) -> SpanAttributes {
        base_attributes(&self.provider, &self.model)
    }
}

impl LazyStreamObserver for ModelRequestObserver {
    fn on_event(&self, event: &AssistantMessageEvent) {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let Some(span) = active.span.clone() else {
            return;
        };
        if active.first {
            active.first = false;
            span.add_event(TELEMETRY_AI_FIRST_CHUNK, SpanAttributes::new());
            let elapsed = (self.clock)() - self.started;
            self.instruments.first_chunk_duration.record(
                elapsed,
                Some(&self.attributes()),
                Some(&*span),
            );
        }
        let block = |kind: &str, index: usize, chars: usize, tool: Option<&str>| {
            let mut attributes = SpanAttributes::new();
            attributes.insert("type".into(), text(kind));
            attributes.insert("index".into(), number(index as f64));
            attributes.insert("chars".into(), number(chars as f64));
            if let Some(tool) = tool {
                attributes.insert("tool".into(), text(tool));
            }
            span.add_event(TELEMETRY_AI_BLOCK, attributes);
        };
        match event {
            AssistantMessageEvent::ToolCallDelta {
                content_index,
                delta,
                ..
            } => {
                *active.tool_chars.entry(*content_index).or_insert(0) += utf16_len(delta);
            }
            AssistantMessageEvent::TextEnd {
                content_index,
                content,
                ..
            } => block("text", *content_index, utf16_len(content), None),
            AssistantMessageEvent::ThinkingEnd {
                content_index,
                content,
                ..
            } => block("thinking", *content_index, utf16_len(content), None),
            AssistantMessageEvent::ToolCallEnd {
                content_index,
                tool_call,
                ..
            } => {
                let chars = active.tool_chars.remove(content_index).unwrap_or(0);
                let name = match tool_call {
                    AssistantContent::ToolCall(call) => call.name.as_str(),
                    _ => "",
                };
                block("tool_call", *content_index, chars, Some(name));
            }
            _ => {}
        }
    }

    fn on_result(&self, result: Option<&AssistantMessage>) {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let (Some(message), Some(span)) = (result, active.span.clone()) {
            let mut end = SpanAttributes::new();
            end.insert("stop".into(), text(stop_name(message.stop_reason)));
            end.insert("usage.input".into(), number(message.usage.input as f64));
            end.insert("usage.output".into(), number(message.usage.output as f64));
            end.insert(
                "usage.cache_read".into(),
                number(message.usage.cache_read as f64),
            );
            end.insert(
                "usage.cache_write".into(),
                number(message.usage.cache_write as f64),
            );
            end.insert("cost.total".into(), number(message.usage.cost.total));
            if let Some(id) = &message.response_id {
                end.insert("response.id".into(), text(id));
            }
            span.set_attributes(end);
            if message.stop_reason == StopReason::Error {
                span.set_status(SpanStatus::Error {
                    error: Some(SpanError {
                        name: "provider_error".into(),
                        message: owned_slice(
                            message.error_message.as_deref().unwrap_or(""),
                            0,
                            Some(ERROR_MESSAGE_LIMIT),
                        ),
                    }),
                });
            }
            let mut tagged = self.attributes();
            tagged.insert("stop".into(), text(stop_name(message.stop_reason)));
            let elapsed = (self.clock)() - self.started;
            self.instruments
                .request_duration
                .record(elapsed, Some(&tagged), Some(&*span));
            let final_poll = !self.poll
                || !matches!(
                    message.stop_reason,
                    StopReason::Pending | StopReason::Deferred
                );
            if final_poll {
                for (kind, value) in [
                    ("input", message.usage.input as f64),
                    ("output", message.usage.output as f64),
                    ("cache_read", message.usage.cache_read as f64),
                    ("cache_write", message.usage.cache_write as f64),
                ] {
                    let mut attributes = self.attributes();
                    attributes.insert("kind".into(), text(kind));
                    self.instruments.tokens.add(value, Some(&attributes));
                }
                self.instruments
                    .cost
                    .add(message.usage.cost.total, Some(&self.attributes()));
            }
        }
        if let Some(finish) = active.finish.take() {
            let _ = finish.send(());
        }
    }
}

pub fn observe_model_request(
    instruments: &TelemetryInstruments,
    model: &Model,
    telemetry: Option<&SpanHandle>,
    reasoning: Option<&str>,
    poll: bool,
) -> Arc<dyn LazyStreamObserver> {
    observe_model_request_with_clock(
        instruments,
        model,
        telemetry,
        reasoning,
        poll,
        system_monotonic_clock(),
    )
}

pub fn observe_model_request_with_clock(
    instruments: &TelemetryInstruments,
    model: &Model,
    telemetry: Option<&SpanHandle>,
    reasoning: Option<&str>,
    poll: bool,
    clock: MonotonicClock,
) -> Arc<dyn LazyStreamObserver> {
    let instruments = instruments.get(telemetry);
    let started = clock();
    let (finish, finished) = oneshot::channel::<()>();
    let observer = Arc::new(ModelRequestObserver {
        instruments,
        provider: model.provider.clone(),
        model: model.id.clone(),
        poll,
        started,
        clock,
        active: Mutex::new(Active {
            span: None,
            first: true,
            tool_chars: HashMap::new(),
            finish: Some(finish),
        }),
    });
    let mut attributes = base_attributes(&model.provider, &model.id);
    attributes.insert("api".into(), text(&model.api));
    if let Some(reasoning) = reasoning {
        attributes.insert("reasoning".into(), text(reasoning));
    }
    let schemas = [ai_telemetry_schema()];
    let context: &dyn TelemetryContext = match telemetry {
        Some(span) => &**span,
        None => &NOOP_TELEMETRY_CONTEXT,
    };
    let starter = create_typed_span_starter(context, &schemas);
    let name = if poll {
        TELEMETRY_AI_POLL
    } else {
        TELEMETRY_AI_REQUEST
    };
    let holder = observer.clone();
    let operation = starter.start_span::<(), (), _, _, _>(name, attributes, move |span, _| {
        holder
            .active
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .span = Some(span);
        async move {
            let _ = finished.await;
            Ok::<(), SpanFailure<()>>(())
        }
    });
    tokio::spawn(operation);
    observer
}
