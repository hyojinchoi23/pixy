#![forbid(unsafe_code)]

pub mod memory;
pub mod metrics;
pub mod noop;
pub mod render;
pub mod testing;

use std::any::Any;
use std::future::{Future, ready};
use std::num::NonZeroUsize;
use std::ops::Deref;
use std::sync::Arc;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

pub use memory::{
    InMemoryTelemetryContext, RecordedTelemetryEvent, RecordedTelemetryLink,
    RecordedTelemetryMeasurement, RecordedTelemetrySpan, TelemetryClock, TelemetryTimeSource,
    telemetry_now,
};
pub use metrics::{
    HistogramOptions, InstrumentOptions, MetricKind, TelemetryCounter, TelemetryHistogram,
    TelemetryMetricAttributeDefinition, TelemetryMetricDefinition, TelemetryMetrics,
    TelemetryUpDownCounter, TypedTelemetryMetrics, create_typed_metrics,
};
pub use noop::{NOOP_TELEMETRY_CONTEXT, NOOP_TELEMETRY_METRICS, NOOP_TELEMETRY_PROPAGATION};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AttributeValue {
    String(String),
    Number(f64),
    Boolean(bool),
    Strings(Vec<String>),
    Numbers(Vec<f64>),
    Booleans(Vec<bool>),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ScalarAttributeValue {
    String(String),
    Number(f64),
    Boolean(bool),
}

impl ScalarAttributeValue {
    fn matches(&self, value: &AttributeValue) -> bool {
        match (self, value) {
            (Self::String(left), AttributeValue::String(right)) => left == right,
            (Self::Number(left), AttributeValue::Number(right)) => left == right,
            (Self::Boolean(left), AttributeValue::Boolean(right)) => left == right,
            _ => false,
        }
    }
}

pub type SpanAttributes = IndexMap<String, AttributeValue>;
pub type AttributeEqualities = IndexMap<String, ScalarAttributeValue>;

/// Opaque, JSON-serializable adapter-owned propagation data.
pub type TelemetryCarrier = IndexMap<String, String>;

pub enum TelemetryHandle<T: ?Sized + 'static> {
    Shared(Arc<T>),
    Static(&'static T),
}

impl<T: ?Sized> Clone for TelemetryHandle<T> {
    fn clone(&self) -> Self {
        match self {
            Self::Shared(value) => Self::Shared(Arc::clone(value)),
            Self::Static(value) => Self::Static(value),
        }
    }
}

impl<T: ?Sized> Deref for TelemetryHandle<T> {
    type Target = T;

    fn deref(&self) -> &T {
        match self {
            Self::Shared(value) => value,
            Self::Static(value) => value,
        }
    }
}

pub type ContextHandle = TelemetryHandle<dyn TelemetryContext>;
pub type SpanHandle = TelemetryHandle<dyn TelemetrySpan>;

impl From<SpanHandle> for ContextHandle {
    fn from(span: SpanHandle) -> Self {
        match span {
            TelemetryHandle::Shared(span) => Self::Shared(span),
            TelemetryHandle::Static(span) => Self::Static(span),
        }
    }
}

/// Optional transport capability implemented by the application's telemetry adapter.
pub trait TelemetryPropagation: Send + Sync {
    fn inject(&self, context: &dyn TelemetryContext) -> Option<TelemetryCarrier>;

    /// Absent or unknown carriers use the root; recognized identifiers are opaque strings.
    fn extract(&self, carrier: Option<&TelemetryCarrier>) -> ContextHandle;

    fn extract_json(&self, carrier: &serde_json::Value) -> ContextHandle {
        let decoded = carrier.as_object().map(|entries| {
            entries
                .iter()
                .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
                .collect()
        });
        self.extract(decoded.as_ref())
    }
}

#[derive(Clone)]
pub struct SpanLink {
    pub context: ContextHandle,
    pub attributes: SpanAttributes,
}

impl SpanLink {
    pub fn new(context: impl Into<ContextHandle>) -> Self {
        Self {
            context: context.into(),
            attributes: SpanAttributes::new(),
        }
    }
}

#[derive(Clone, Default)]
pub struct SpanOptions {
    pub name: String,
    pub attributes: SpanAttributes,
    pub links: Vec<SpanLink>,
}

impl SpanOptions {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpanError {
    pub name: String,
    pub message: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum SpanStatus {
    #[default]
    Ok,
    Error {
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<SpanError>,
    },
}

pub struct SpanFailure<E> {
    pub value: E,
    pub error: Option<SpanError>,
}

impl<E> SpanFailure<E> {
    pub fn new(value: E) -> Self {
        Self { value, error: None }
    }
}

impl From<SpanError> for SpanFailure<SpanError> {
    fn from(error: SpanError) -> Self {
        Self {
            value: error.clone(),
            error: Some(error),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredEvent {
    pub name: String,
    pub time_ms: f64,
    pub attributes: SpanAttributes,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredLink {
    pub trace_id: String,
    pub span_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attributes: Option<SpanAttributes>,
}

/// A settled span snapshot. Times are milliseconds at microsecond resolution.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredSpan {
    pub id: String,
    pub trace_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    pub name: String,
    pub started_ms: f64,
    pub ended_ms: f64,
    pub attributes: SpanAttributes,
    pub events: Vec<StoredEvent>,
    pub links: Vec<StoredLink>,
    pub status: SpanStatus,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredTrace {
    pub trace_id: String,
    pub spans: Vec<StoredSpan>,
}

#[derive(Clone, Debug, Default)]
pub struct TraceQuery {
    pub name: Option<String>,
    pub attributes: Option<AttributeEqualities>,
    pub errors: bool,
    pub start_min: Option<f64>,
    pub start_max: Option<f64>,
    pub limit: Option<NonZeroUsize>,
    pub cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TracePage {
    pub traces: Vec<StoredTrace>,
    pub cursor: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct MetricQuery {
    pub name: String,
    pub start_min: Option<f64>,
    pub start_max: Option<f64>,
    pub attributes: AttributeEqualities,
}

impl MetricQuery {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredMetric {
    pub interval_ms: f64,
    pub name: String,
    pub kind: MetricKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    pub attributes: SpanAttributes,
    pub count: u64,
    pub sum: f64,
    pub min: f64,
    pub max: f64,
}

pub trait TelemetryStore: Send + Sync {
    fn find_traces(
        &self,
        query: TraceQuery,
    ) -> impl Future<Output = Result<TracePage, serde_json::Error>> + Send;
    fn get_trace(&self, trace_id: &str) -> impl Future<Output = Option<StoredTrace>> + Send;
    fn find_metrics(&self, query: MetricQuery) -> impl Future<Output = Vec<StoredMetric>> + Send;
}

/// Adapter contract for trusted typed inputs.
pub trait TelemetryContext: Any + Send + Sync {
    fn metrics(&self) -> Option<&dyn TelemetryMetrics> {
        None
    }
    fn propagation(&self) -> Option<&dyn TelemetryPropagation> {
        None
    }

    fn begin_span(&self, options: SpanOptions) -> SpanGuard;
}

pub trait TelemetrySpan: TelemetryContext {
    fn add_link(&self, link: SpanLink);
    fn add_event(&self, name: &str, attributes: SpanAttributes);
    fn set_attributes(&self, attributes: SpanAttributes);
    fn set_status(&self, status: SpanStatus);
}

pub struct SpanGuard {
    span: SpanHandle,
    settle: Option<Box<dyn FnOnce(SpanStatus) + Send>>,
}

impl SpanGuard {
    pub fn new(span: SpanHandle, settle: impl FnOnce(SpanStatus) + Send + 'static) -> Self {
        Self {
            span,
            settle: Some(Box::new(settle)),
        }
    }

    pub fn inert(span: SpanHandle) -> Self {
        Self { span, settle: None }
    }

    fn finish(&mut self, status: SpanStatus) {
        if let Some(settle) = self.settle.take() {
            settle(status);
        }
    }
}

impl Drop for SpanGuard {
    fn drop(&mut self) {
        self.finish(SpanStatus::Error { error: None });
    }
}

pub trait TelemetryContextExt: TelemetryContext {
    /// Invokes the callback immediately and settles the span when the returned future completes.
    fn start_span<T, E, F, C>(
        &self,
        options: SpanOptions,
        callback: C,
    ) -> impl Future<Output = Result<T, E>> + use<Self, T, E, F, C>
    where
        C: FnOnce(SpanHandle) -> F,
        F: Future<Output = Result<T, SpanFailure<E>>>,
    {
        run_span(self.begin_span(options), callback)
    }

    fn start_span_sync<T, E, C>(
        &self,
        options: SpanOptions,
        callback: C,
    ) -> impl Future<Output = Result<T, E>> + use<Self, T, E, C>
    where
        C: FnOnce(SpanHandle) -> Result<T, SpanFailure<E>>,
    {
        self.start_span(options, |span| ready(callback(span)))
    }
}

impl<T: TelemetryContext + ?Sized> TelemetryContextExt for T {}

fn run_span<T, E, F, C>(
    mut guard: SpanGuard,
    callback: C,
) -> impl Future<Output = Result<T, E>> + use<T, E, F, C>
where
    C: FnOnce(SpanHandle) -> F,
    F: Future<Output = Result<T, SpanFailure<E>>>,
{
    let operation = callback(guard.span.clone());
    async move {
        match operation.await {
            Ok(value) => {
                guard.finish(SpanStatus::Ok);
                Ok(value)
            }
            Err(failure) => {
                guard.finish(SpanStatus::Error {
                    error: failure.error,
                });
                Err(failure.value)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TelemetryCardinality {
    Low,
    High,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TelemetryAttributeMetadata {
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sensitive: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cardinality: Option<TelemetryCardinality>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub enum TelemetryAttributeType {
    #[serde(rename = "string")]
    String {
        #[serde(skip_serializing_if = "Option::is_none")]
        values: Option<Vec<String>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        examples: Option<Vec<String>>,
    },
    #[serde(rename = "number")]
    Number {
        #[serde(skip_serializing_if = "Option::is_none")]
        values: Option<Vec<f64>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        examples: Option<Vec<f64>>,
    },
    #[serde(rename = "boolean")]
    Boolean {
        #[serde(skip_serializing_if = "Option::is_none")]
        values: Option<Vec<bool>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        examples: Option<Vec<bool>>,
    },
    #[serde(rename = "string[]")]
    Strings {
        #[serde(skip_serializing_if = "Option::is_none")]
        element_values: Option<Vec<String>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        examples: Option<Vec<Vec<String>>>,
    },
    #[serde(rename = "number[]")]
    Numbers {
        #[serde(skip_serializing_if = "Option::is_none")]
        element_values: Option<Vec<f64>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        examples: Option<Vec<Vec<f64>>>,
    },
    #[serde(rename = "boolean[]")]
    Booleans {
        #[serde(skip_serializing_if = "Option::is_none")]
        element_values: Option<Vec<bool>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        examples: Option<Vec<Vec<bool>>>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TelemetryAttributeDefinition {
    #[serde(flatten)]
    pub metadata: TelemetryAttributeMetadata,
    #[serde(flatten)]
    pub attribute_type: TelemetryAttributeType,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TelemetryStartAttributeDefinition {
    #[serde(flatten)]
    pub definition: TelemetryAttributeDefinition,
    pub required: bool,
}

pub type TelemetryEventAttributeDefinition = TelemetryStartAttributeDefinition;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TelemetryEventDefinition {
    pub description: String,
    pub attributes: IndexMap<String, TelemetryEventAttributeDefinition>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TelemetryParentDefinition {
    Any,
    RootOrExternal,
    Spans { spans: Vec<String> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TelemetryDefaultStatus {
    Ok,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TelemetryStatusDefinition {
    pub default: TelemetryDefaultStatus,
    pub error_when: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TelemetrySpanDefinition {
    pub description: String,
    pub parents: TelemetryParentDefinition,
    pub start_attributes: IndexMap<String, TelemetryStartAttributeDefinition>,
    pub end_attributes: IndexMap<String, TelemetryAttributeDefinition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub events: Option<IndexMap<String, TelemetryEventDefinition>>,
    pub status: TelemetryStatusDefinition,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TelemetrySchemaDefinition {
    pub version: f64,
    pub spans: IndexMap<String, TelemetrySpanDefinition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metrics: Option<IndexMap<String, TelemetryMetricDefinition>>,
}

/// Identity helper for serializable telemetry schema data.
pub fn define_telemetry_schema<T>(schema: T) -> T {
    schema
}

enum StarterContext<'a> {
    Borrowed(&'a dyn TelemetryContext),
    Span(SpanHandle),
}

pub struct TypedSpanStarter<'a> {
    context: StarterContext<'a>,
}

impl TypedSpanStarter<'_> {
    pub fn start_span<T, E, F, N, C>(
        &self,
        name: N,
        attributes: SpanAttributes,
        callback: C,
    ) -> impl Future<Output = Result<T, E>> + use<T, E, F, N, C>
    where
        N: Into<String>,
        C: FnOnce(SpanHandle, TypedSpanStarter<'static>) -> F,
        F: Future<Output = Result<T, SpanFailure<E>>>,
    {
        let context: &dyn TelemetryContext = match &self.context {
            StarterContext::Borrowed(context) => *context,
            StarterContext::Span(span) => &**span,
        };
        let options = SpanOptions {
            name: name.into(),
            attributes,
            links: Vec::new(),
        };
        run_span(context.begin_span(options), |span| {
            let child = TypedSpanStarter {
                context: StarterContext::Span(span.clone()),
            };
            callback(span, child)
        })
    }
}

/// Binds span starters to a parent context. Schema values do not affect recording.
pub fn create_typed_span_starter<'a>(
    context: &'a dyn TelemetryContext,
    _schemas: &[TelemetrySchemaDefinition],
) -> TypedSpanStarter<'a> {
    TypedSpanStarter {
        context: StarterContext::Borrowed(context),
    }
}
