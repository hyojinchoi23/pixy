use std::any::Any;
use std::sync::{Arc, Weak};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use indexmap::IndexMap;
use parking_lot::Mutex;
use pixy_identity::{SESSION_MEMORY_SCOPE, SESSION_MEMORY_SPAN, SESSION_MEMORY_TRACE};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::metrics::{CounterHandle, HistogramHandle, UpDownCounterHandle};
use crate::{
    AttributeEqualities, ContextHandle, HistogramOptions, InstrumentOptions, MetricKind,
    MetricQuery, SpanAttributes, SpanGuard, SpanLink, SpanOptions, SpanStatus, StoredEvent,
    StoredLink, StoredMetric, StoredSpan, StoredTrace, TelemetryCarrier, TelemetryContext,
    TelemetryCounter, TelemetryHandle, TelemetryHistogram, TelemetryMetrics, TelemetryPropagation,
    TelemetrySpan, TelemetryStore, TelemetryUpDownCounter, TracePage, TraceQuery,
};

const TOLERANCE_MS: f64 = 10.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecordedTelemetryEvent {
    pub name: String,
    pub attributes: SpanAttributes,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecordedTelemetryLink {
    pub context: TelemetryCarrier,
    pub attributes: SpanAttributes,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedTelemetrySpan {
    pub id: u64,
    /// Local parent ID, or None for roots and parents owned by another recorder.
    pub parent_id: Option<f64>,
    pub context: TelemetryCarrier,
    pub parent_context: Option<TelemetryCarrier>,
    pub links: Vec<RecordedTelemetryLink>,
    pub name: String,
    pub attributes: SpanAttributes,
    pub events: Vec<RecordedTelemetryEvent>,
    pub status: SpanStatus,
    pub settled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_sequence: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecordedTelemetryMeasurement {
    pub kind: MetricKind,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boundaries: Option<Vec<f64>>,
    pub value: f64,
    pub attributes: SpanAttributes,
    pub context: Option<TelemetryCarrier>,
}

pub trait TelemetryTimeSource: Send + Sync {
    fn wall_ms(&self) -> f64;
    fn monotonic_ms(&self) -> f64;
}

struct SystemTimeSource(Instant);

impl TelemetryTimeSource for SystemTimeSource {
    fn wall_ms(&self) -> f64 {
        let now = SystemTime::now();
        match now.duration_since(UNIX_EPOCH) {
            Ok(elapsed) => (elapsed.as_secs_f64() * 1000.0).floor(),
            Err(error) => (-error.duration().as_secs_f64() * 1000.0).floor(),
        }
    }

    fn monotonic_ms(&self) -> f64 {
        self.0.elapsed().as_secs_f64() * 1000.0
    }
}

pub struct TelemetryClock {
    source: Box<dyn TelemetryTimeSource>,
    anchor: Mutex<f64>,
}

impl Default for TelemetryClock {
    fn default() -> Self {
        Self::new(SystemTimeSource(Instant::now()))
    }
}

impl TelemetryClock {
    pub fn new(source: impl TelemetryTimeSource + 'static) -> Self {
        let anchor = source.wall_ms() - source.monotonic_ms();
        Self {
            source: Box::new(source),
            anchor: Mutex::new(anchor),
        }
    }
}

/// Returns wall-clock milliseconds rounded to the microsecond, using an anchored monotonic clock.
pub fn telemetry_now(clock: &TelemetryClock) -> f64 {
    let mut anchor = clock.anchor.lock();
    let monotonic = clock.source.monotonic_ms();
    let wall = clock.source.wall_ms();
    if (*anchor + monotonic - wall).abs() > TOLERANCE_MS {
        *anchor = wall - monotonic;
    }
    microseconds(*anchor + monotonic)
}

pub(crate) fn microseconds(ms: f64) -> f64 {
    let scaled = ms * 1000.0;
    let floor = scaled.floor();
    let rounded = if scaled - floor >= 0.5 {
        floor + 1.0
    } else {
        floor
    };
    rounded / 1000.0
}

#[derive(Clone)]
struct Carrier {
    scope: String,
    span: String,
    trace_id: String,
}

impl Carrier {
    fn from_wire(wire: &TelemetryCarrier) -> Option<Self> {
        Some(Self {
            scope: wire.get(SESSION_MEMORY_SCOPE)?.clone(),
            span: wire.get(SESSION_MEMORY_SPAN)?.clone(),
            trace_id: wire.get(SESSION_MEMORY_TRACE)?.clone(),
        })
    }

    fn id(&self) -> String {
        format!("{}:{}", self.scope, self.span)
    }

    fn to_wire(&self) -> TelemetryCarrier {
        IndexMap::from([
            (SESSION_MEMORY_SCOPE.to_owned(), self.scope.clone()),
            (SESSION_MEMORY_SPAN.to_owned(), self.span.clone()),
            (SESSION_MEMORY_TRACE.to_owned(), self.trace_id.clone()),
        ])
    }
}

struct Parent {
    carrier: Carrier,
    local_id: Option<f64>,
}

struct Recording {
    carrier: Carrier,
    parent: Option<Parent>,
    id: u64,
    name: String,
    attributes: SpanAttributes,
    links: Vec<RecordingLink>,
    events: Vec<StoredEvent>,
    status: SpanStatus,
    explicit_status: bool,
    started_ms: f64,
    started_on_clock: f64,
    end: Option<RecordingEnd>,
}

struct RecordingEnd {
    ended_ms: f64,
    sequence: u64,
}

impl Recording {
    fn stored_span(&self) -> Option<StoredSpan> {
        Some(StoredSpan {
            id: self.carrier.id(),
            trace_id: self.carrier.trace_id.clone(),
            parent_id: self.parent.as_ref().map(|parent| parent.carrier.id()),
            name: self.name.clone(),
            started_ms: self.started_ms,
            ended_ms: self.end.as_ref()?.ended_ms,
            attributes: self.attributes.clone(),
            links: self
                .links
                .iter()
                .map(|link| StoredLink {
                    trace_id: link.carrier.trace_id.clone(),
                    span_id: link.carrier.id(),
                    attributes: Some(link.attributes.clone()),
                })
                .collect(),
            events: self.events.clone(),
            status: self.status.clone(),
        })
    }

    fn snapshot(&self) -> RecordedTelemetrySpan {
        RecordedTelemetrySpan {
            id: self.id,
            parent_id: self.parent.as_ref().and_then(|parent| parent.local_id),
            context: self.carrier.to_wire(),
            parent_context: self.parent.as_ref().map(|parent| parent.carrier.to_wire()),
            links: self
                .links
                .iter()
                .map(|link| RecordedTelemetryLink {
                    context: link.carrier.to_wire(),
                    attributes: link.attributes.clone(),
                })
                .collect(),
            name: self.name.clone(),
            attributes: self.attributes.clone(),
            events: self
                .events
                .iter()
                .map(|event| RecordedTelemetryEvent {
                    name: event.name.clone(),
                    attributes: event.attributes.clone(),
                })
                .collect(),
            status: self.status.clone(),
            settled: self.end.is_some(),
            end_sequence: self.end.as_ref().map(|end| end.sequence),
        }
    }
}

struct RecordingLink {
    carrier: Carrier,
    attributes: SpanAttributes,
}

fn recording_link(link: SpanLink) -> Option<RecordingLink> {
    Some(RecordingLink {
        carrier: context_carrier(&*link.context)?.clone(),
        attributes: link.attributes,
    })
}

struct Measurement {
    interval_ms: f64,
    snapshot: RecordedTelemetryMeasurement,
}

#[derive(Default)]
struct State {
    spans: Vec<Recording>,
    measurements: Vec<Measurement>,
    end_sequence: u64,
}

struct Recorder {
    scope: String,
    clock: Arc<TelemetryClock>,
    state: Mutex<State>,
    own: Weak<Self>,
}

impl Recorder {
    fn shared(&self) -> Arc<Self> {
        // INFALLIBLE: A recorder is constructed and accessed only through its owning Arc.
        self.own.upgrade().expect("live recorder has an owner")
    }

    fn begin(
        &self,
        options: SpanOptions,
        parent: Option<Parent>,
        active_parent: Option<usize>,
    ) -> SpanGuard {
        let mut state = self.state.lock();
        if active_parent.is_some_and(|index| state.spans[index].end.is_some()) {
            return SpanGuard::inert(TelemetryHandle::Shared(Arc::new(InertSpan(self.shared()))));
        }

        let index = state.spans.len();
        let id = index as u64 + 1;
        let carrier = Carrier {
            scope: self.scope.clone(),
            span: id.to_string(),
            trace_id: parent.as_ref().map_or_else(
                || format!("{}:{id}", self.scope),
                |parent| parent.carrier.trace_id.clone(),
            ),
        };
        let recording = Recording {
            carrier: carrier.clone(),
            parent,
            id,
            name: options.name,
            attributes: options.attributes,
            links: options
                .links
                .into_iter()
                .filter_map(recording_link)
                .collect(),
            events: Vec::new(),
            status: SpanStatus::Ok,
            explicit_status: false,
            started_ms: telemetry_now(&self.clock),
            started_on_clock: self.clock.source.monotonic_ms(),
            end: None,
        };
        state.spans.push(recording);

        let recorder = self.shared();
        let span = MemorySpan {
            recorder: Arc::clone(&recorder),
            index,
            carrier,
        };
        SpanGuard::new(TelemetryHandle::Shared(Arc::new(span)), move |status| {
            recorder.settle(index, status);
        })
    }

    fn settle(&self, index: usize, status: SpanStatus) {
        let mut state = self.state.lock();
        state.end_sequence += 1;
        let sequence = state.end_sequence;
        let span = &mut state.spans[index];
        if !span.explicit_status {
            span.status = status;
        }
        span.end = Some(RecordingEnd {
            ended_ms: microseconds(
                span.started_ms + self.clock.source.monotonic_ms() - span.started_on_clock,
            ),
            sequence,
        });
    }

    fn stored_spans(&self) -> Vec<StoredSpan> {
        let mut spans: Vec<_> = self
            .state
            .lock()
            .spans
            .iter()
            .filter_map(Recording::stored_span)
            .collect();
        spans.sort_by(|a, b| {
            a.started_ms
                .total_cmp(&b.started_ms)
                .then_with(|| js_string_cmp(&a.id, &b.id))
        });
        spans
    }

    fn instrument(
        &self,
        kind: MetricKind,
        name: &str,
        options: Option<&InstrumentOptions>,
        boundaries: Option<&[f64]>,
    ) -> Arc<Instrument> {
        Arc::new(Instrument {
            recorder: self.shared(),
            kind,
            name: name.to_owned(),
            options: options.cloned().unwrap_or_default(),
            boundaries: boundaries.map(<[f64]>::to_vec),
        })
    }
}

fn js_string_cmp(left: &str, right: &str) -> std::cmp::Ordering {
    left.encode_utf16().cmp(right.encode_utf16())
}

fn context_carrier(context: &dyn TelemetryContext) -> Option<&Carrier> {
    let value = context as &dyn Any;
    if let Some(span) = value.downcast_ref::<MemorySpan>() {
        return Some(&span.carrier);
    }
    value
        .downcast_ref::<ExtractedParent>()
        .map(|parent| &parent.carrier)
}

/// Backend-neutral reference implementation that records spans in process memory.
#[derive(Clone)]
pub struct InMemoryTelemetryContext(Arc<Recorder>);

impl Default for InMemoryTelemetryContext {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemoryTelemetryContext {
    pub fn new() -> Self {
        Self::with_clock(Arc::new(TelemetryClock::default()))
    }

    pub fn with_clock(clock: Arc<TelemetryClock>) -> Self {
        Self(Arc::new_cyclic(|own| Recorder {
            scope: Uuid::new_v4().to_string(),
            clock,
            state: Mutex::new(State::default()),
            own: own.clone(),
        }))
    }

    pub fn context_handle(&self) -> ContextHandle {
        TelemetryHandle::Shared(self.0.clone())
    }

    /// Returns detached measurements in recording order, without aggregation.
    pub fn get_metrics(&self) -> Vec<RecordedTelemetryMeasurement> {
        self.0
            .state
            .lock()
            .measurements
            .iter()
            .map(|measurement| measurement.snapshot.clone())
            .collect()
    }

    /// Returns detached snapshots in span-start order.
    pub fn get_spans(&self) -> Vec<RecordedTelemetrySpan> {
        self.0
            .state
            .lock()
            .spans
            .iter()
            .map(Recording::snapshot)
            .collect()
    }
}

impl TelemetryContext for InMemoryTelemetryContext {
    fn metrics(&self) -> Option<&dyn TelemetryMetrics> {
        self.0.metrics()
    }
    fn propagation(&self) -> Option<&dyn TelemetryPropagation> {
        self.0.propagation()
    }

    fn begin_span(&self, options: SpanOptions) -> SpanGuard {
        self.0.begin_span(options)
    }
}

impl TelemetryPropagation for InMemoryTelemetryContext {
    fn inject(&self, context: &dyn TelemetryContext) -> Option<TelemetryCarrier> {
        self.0.inject(context)
    }

    fn extract(&self, carrier: Option<&TelemetryCarrier>) -> ContextHandle {
        self.0.extract(carrier)
    }
}

impl TelemetryMetrics for InMemoryTelemetryContext {
    fn counter(&self, name: &str, options: Option<&InstrumentOptions>) -> CounterHandle {
        self.0.counter(name, options)
    }

    fn up_down_counter(
        &self,
        name: &str,
        options: Option<&InstrumentOptions>,
    ) -> UpDownCounterHandle {
        self.0.up_down_counter(name, options)
    }

    fn histogram(&self, name: &str, options: Option<&HistogramOptions>) -> HistogramHandle {
        self.0.histogram(name, options)
    }
}

impl TelemetryContext for Recorder {
    fn metrics(&self) -> Option<&dyn TelemetryMetrics> {
        Some(self)
    }
    fn propagation(&self) -> Option<&dyn TelemetryPropagation> {
        Some(self)
    }

    fn begin_span(&self, options: SpanOptions) -> SpanGuard {
        self.begin(options, None, None)
    }
}

impl TelemetryPropagation for Recorder {
    fn inject(&self, context: &dyn TelemetryContext) -> Option<TelemetryCarrier> {
        context_carrier(context).map(Carrier::to_wire)
    }

    fn extract(&self, carrier: Option<&TelemetryCarrier>) -> ContextHandle {
        let recorder = self.shared();
        let Some(carrier) = carrier.and_then(Carrier::from_wire) else {
            return TelemetryHandle::Shared(recorder);
        };
        TelemetryHandle::Shared(Arc::new(ExtractedParent { recorder, carrier }))
    }
}

impl TelemetryMetrics for Recorder {
    fn counter(&self, name: &str, options: Option<&InstrumentOptions>) -> CounterHandle {
        TelemetryHandle::Shared(self.instrument(MetricKind::Counter, name, options, None))
    }

    fn up_down_counter(
        &self,
        name: &str,
        options: Option<&InstrumentOptions>,
    ) -> UpDownCounterHandle {
        TelemetryHandle::Shared(self.instrument(MetricKind::UpDownCounter, name, options, None))
    }

    fn histogram(&self, name: &str, options: Option<&HistogramOptions>) -> HistogramHandle {
        TelemetryHandle::Shared(self.instrument(
            MetricKind::Histogram,
            name,
            options.map(|o| &o.instrument),
            options.and_then(|o| o.boundaries.as_deref()),
        ))
    }
}

struct ExtractedParent {
    recorder: Arc<Recorder>,
    carrier: Carrier,
}

impl TelemetryContext for ExtractedParent {
    fn metrics(&self) -> Option<&dyn TelemetryMetrics> {
        self.recorder.metrics()
    }
    fn propagation(&self) -> Option<&dyn TelemetryPropagation> {
        self.recorder.propagation()
    }

    fn begin_span(&self, options: SpanOptions) -> SpanGuard {
        let parent = Parent {
            local_id: (self.carrier.scope == self.recorder.scope)
                .then(|| local_span_number(&self.carrier.span)),
            carrier: self.carrier.clone(),
        };
        self.recorder.begin(options, Some(parent), None)
    }
}

fn local_span_number(span: &str) -> f64 {
    let span =
        span.trim_matches(|character: char| character.is_whitespace() || character == '\u{feff}');
    if span.is_empty() {
        return 0.0;
    }
    if let Some((prefix, digits)) = span.split_at_checked(2) {
        let radix = match prefix {
            "0x" | "0X" => Some(16),
            "0o" | "0O" => Some(8),
            "0b" | "0B" => Some(2),
            _ => None,
        };
        if let Some(radix) = radix {
            if digits.is_empty() {
                return f64::NAN;
            }
            return digits
                .chars()
                .try_fold(0.0, |value, digit| {
                    Some(value * f64::from(radix) + f64::from(digit.to_digit(radix)?))
                })
                .unwrap_or(f64::NAN);
        }
    }
    match span {
        "Infinity" | "+Infinity" => f64::INFINITY,
        "-Infinity" => f64::NEG_INFINITY,
        number
            if number
                .bytes()
                .all(|byte| byte.is_ascii_digit() || b"+-.eE".contains(&byte)) =>
        {
            number.parse().unwrap_or(f64::NAN)
        }
        _ => f64::NAN,
    }
}

struct MemorySpan {
    recorder: Arc<Recorder>,
    index: usize,
    carrier: Carrier,
}

impl MemorySpan {
    fn record(&self, update: impl FnOnce(&mut Recording)) {
        let mut state = self.recorder.state.lock();
        let span = &mut state.spans[self.index];
        if span.end.is_none() {
            update(span);
        }
    }
}

impl TelemetryContext for MemorySpan {
    fn metrics(&self) -> Option<&dyn TelemetryMetrics> {
        self.recorder.metrics()
    }
    fn propagation(&self) -> Option<&dyn TelemetryPropagation> {
        self.recorder.propagation()
    }

    fn begin_span(&self, options: SpanOptions) -> SpanGuard {
        let parent = Parent {
            carrier: self.carrier.clone(),
            local_id: Some(local_span_number(&self.carrier.span)),
        };
        self.recorder.begin(options, Some(parent), Some(self.index))
    }
}

impl TelemetrySpan for MemorySpan {
    fn add_link(&self, link: SpanLink) {
        self.record(|span| {
            if let Some(link) = recording_link(link) {
                span.links.push(link);
            }
        });
    }

    fn add_event(&self, name: &str, attributes: SpanAttributes) {
        self.record(|span| {
            span.events.push(StoredEvent {
                name: name.to_owned(),
                time_ms: microseconds(
                    self.recorder.clock.source.monotonic_ms() - span.started_on_clock,
                ),
                attributes,
            })
        });
    }

    fn set_attributes(&self, attributes: SpanAttributes) {
        self.record(|span| span.attributes.extend(attributes));
    }

    fn set_status(&self, status: SpanStatus) {
        self.record(|span| {
            span.status = status;
            span.explicit_status = true;
        });
    }
}

struct InertSpan(Arc<Recorder>);

impl TelemetryContext for InertSpan {
    fn metrics(&self) -> Option<&dyn TelemetryMetrics> {
        self.0.metrics()
    }
    fn propagation(&self) -> Option<&dyn TelemetryPropagation> {
        self.0.propagation()
    }

    fn begin_span(&self, _: SpanOptions) -> SpanGuard {
        SpanGuard::inert(TelemetryHandle::Shared(Arc::new(Self(Arc::clone(&self.0)))))
    }
}

impl TelemetrySpan for InertSpan {
    fn add_link(&self, _: SpanLink) {}
    fn add_event(&self, _: &str, _: SpanAttributes) {}
    fn set_attributes(&self, _: SpanAttributes) {}
    fn set_status(&self, _: SpanStatus) {}
}

struct Instrument {
    recorder: Arc<Recorder>,
    kind: MetricKind,
    name: String,
    options: InstrumentOptions,
    boundaries: Option<Vec<f64>>,
}

impl Instrument {
    fn measure(
        &self,
        value: f64,
        attributes: Option<&SpanAttributes>,
        context: Option<&dyn TelemetryContext>,
    ) {
        let mut state = self.recorder.state.lock();
        let interval_ms = (self.recorder.clock.source.wall_ms() / 10_000.0).floor() * 10_000.0;
        state.measurements.push(Measurement {
            interval_ms,
            snapshot: RecordedTelemetryMeasurement {
                kind: self.kind,
                name: self.name.clone(),
                description: self.options.description.clone(),
                unit: self.options.unit.clone(),
                boundaries: self.boundaries.clone(),
                value,
                attributes: attributes.cloned().unwrap_or_default(),
                context: context.and_then(context_carrier).map(Carrier::to_wire),
            },
        });
    }
}

impl TelemetryCounter for Instrument {
    fn add(&self, value: f64, attributes: Option<&SpanAttributes>) {
        self.measure(value, attributes, None);
    }
}

impl TelemetryUpDownCounter for Instrument {
    fn add(&self, value: f64, attributes: Option<&SpanAttributes>) {
        self.measure(value, attributes, None);
    }
}

impl TelemetryHistogram for Instrument {
    fn record(
        &self,
        value: f64,
        attributes: Option<&SpanAttributes>,
        context: Option<&dyn TelemetryContext>,
    ) {
        self.measure(value, attributes, context);
    }
}

fn attributes_match(equalities: &AttributeEqualities, attributes: &SpanAttributes) -> bool {
    equalities.iter().all(|(key, expected)| {
        attributes
            .get(key)
            .is_some_and(|value| expected.matches(value))
    })
}

fn traces_after(span: &StoredSpan, after: (f64, &str)) -> bool {
    span.started_ms < after.0
        || (span.started_ms == after.0 && js_string_cmp(&span.trace_id, after.1).is_gt())
}

fn in_range(value: f64, min: Option<f64>, max: Option<f64>) -> bool {
    min.is_none_or(|min| value >= min) && max.is_none_or(|max| value <= max)
}

impl TelemetryStore for InMemoryTelemetryContext {
    async fn get_trace(&self, trace_id: &str) -> Option<StoredTrace> {
        let spans: Vec<_> = self
            .0
            .stored_spans()
            .into_iter()
            .filter(|span| span.trace_id == trace_id)
            .collect();
        (!spans.is_empty()).then(|| StoredTrace {
            trace_id: trace_id.to_owned(),
            spans,
        })
    }

    async fn find_traces(&self, query: TraceQuery) -> Result<TracePage, serde_json::Error> {
        let after: Option<(f64, String)> = query
            .cursor
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?;
        let mut grouped: IndexMap<String, Vec<StoredSpan>> = IndexMap::new();
        for span in self.0.stored_spans() {
            grouped.entry(span.trace_id.clone()).or_default().push(span);
        }
        let mut matches: Vec<_> = grouped
            .into_iter()
            .filter_map(|(trace_id, spans)| {
                let first = spans.first()?;
                let is_match = query.name.as_ref().is_none_or(|name| *name == first.name)
                    && in_range(first.started_ms, query.start_min, query.start_max)
                    && after
                        .as_ref()
                        .is_none_or(|(ms, id)| traces_after(first, (*ms, id)))
                    && (!query.errors
                        || spans
                            .iter()
                            .any(|span| matches!(span.status, SpanStatus::Error { .. })))
                    && query.attributes.as_ref().is_none_or(|attributes| {
                        spans
                            .iter()
                            .any(|span| attributes_match(attributes, &span.attributes))
                    });
                let started_ms = first.started_ms;
                is_match.then_some((started_ms, StoredTrace { trace_id, spans }))
            })
            .collect();
        matches.sort_by(|(left, a), (right, b)| {
            right
                .total_cmp(left)
                .then_with(|| js_string_cmp(&a.trace_id, &b.trace_id))
        });
        let limit = query.limit.map_or(20, std::num::NonZeroUsize::get);
        let has_more = matches.len() > limit;
        matches.truncate(limit);
        let cursor = if has_more {
            matches
                .last()
                .map(|(time, trace)| serde_json::to_string(&(*time, &trace.trace_id)))
                .transpose()?
        } else {
            None
        };
        Ok(TracePage {
            traces: matches.into_iter().map(|(_, trace)| trace).collect(),
            cursor,
        })
    }

    async fn find_metrics(&self, query: MetricQuery) -> Vec<StoredMetric> {
        self.0
            .state
            .lock()
            .measurements
            .iter()
            .filter_map(|measurement| {
                let snapshot = &measurement.snapshot;
                (snapshot.name == query.name
                    && in_range(measurement.interval_ms, query.start_min, query.start_max)
                    && attributes_match(&query.attributes, &snapshot.attributes))
                .then(|| StoredMetric {
                    interval_ms: measurement.interval_ms,
                    name: snapshot.name.clone(),
                    kind: snapshot.kind,
                    unit: snapshot.unit.clone(),
                    attributes: snapshot.attributes.clone(),
                    count: 1,
                    sum: snapshot.value,
                    min: snapshot.value,
                    max: snapshot.value,
                })
            })
            .collect()
    }
}
