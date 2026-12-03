use crate::metrics::{CounterHandle, HistogramHandle, UpDownCounterHandle};
use crate::{
    ContextHandle, HistogramOptions, InstrumentOptions, SpanAttributes, SpanGuard, SpanLink,
    SpanOptions, SpanStatus, TelemetryCarrier, TelemetryContext, TelemetryCounter, TelemetryHandle,
    TelemetryHistogram, TelemetryMetrics, TelemetryPropagation, TelemetrySpan,
    TelemetryUpDownCounter,
};

pub struct NoopTelemetryContext;
pub struct NoopTelemetryMetrics;
pub struct NoopTelemetryPropagation;
struct NoopCounter;
struct NoopUpDownCounter;
struct NoopHistogram;

/// Shared telemetry context used when an application does not provide one.
pub static NOOP_TELEMETRY_CONTEXT: NoopTelemetryContext = NoopTelemetryContext;
/// Shared instruments that never inspect or retain measurements.
pub static NOOP_TELEMETRY_METRICS: NoopTelemetryMetrics = NoopTelemetryMetrics;
/// Shared propagation capability that neither inspects nor retains its inputs.
pub static NOOP_TELEMETRY_PROPAGATION: NoopTelemetryPropagation = NoopTelemetryPropagation;

static NOOP_COUNTER: NoopCounter = NoopCounter;
static NOOP_UP_DOWN_COUNTER: NoopUpDownCounter = NoopUpDownCounter;
static NOOP_HISTOGRAM: NoopHistogram = NoopHistogram;

impl TelemetryContext for NoopTelemetryContext {
    fn metrics(&self) -> Option<&dyn TelemetryMetrics> {
        Some(&NOOP_TELEMETRY_METRICS)
    }
    fn propagation(&self) -> Option<&dyn TelemetryPropagation> {
        Some(&NOOP_TELEMETRY_PROPAGATION)
    }

    fn begin_span(&self, _: SpanOptions) -> SpanGuard {
        SpanGuard::inert(TelemetryHandle::Static(&NOOP_TELEMETRY_CONTEXT))
    }
}

impl TelemetrySpan for NoopTelemetryContext {
    fn add_link(&self, _: SpanLink) {}
    fn add_event(&self, _: &str, _: SpanAttributes) {}
    fn set_attributes(&self, _: SpanAttributes) {}
    fn set_status(&self, _: SpanStatus) {}
}

impl TelemetryPropagation for NoopTelemetryPropagation {
    fn inject(&self, _: &dyn TelemetryContext) -> Option<TelemetryCarrier> {
        None
    }

    fn extract(&self, _: Option<&TelemetryCarrier>) -> ContextHandle {
        TelemetryHandle::Static(&NOOP_TELEMETRY_CONTEXT)
    }

    fn extract_json(&self, _: &serde_json::Value) -> ContextHandle {
        self.extract(None)
    }
}

impl TelemetryMetrics for NoopTelemetryMetrics {
    fn counter(&self, _: &str, _: Option<&InstrumentOptions>) -> CounterHandle {
        TelemetryHandle::Static(&NOOP_COUNTER)
    }

    fn up_down_counter(&self, _: &str, _: Option<&InstrumentOptions>) -> UpDownCounterHandle {
        TelemetryHandle::Static(&NOOP_UP_DOWN_COUNTER)
    }

    fn histogram(&self, _: &str, _: Option<&HistogramOptions>) -> HistogramHandle {
        TelemetryHandle::Static(&NOOP_HISTOGRAM)
    }
}

impl TelemetryCounter for NoopCounter {
    fn add(&self, _: f64, _: Option<&SpanAttributes>) {}
}

impl TelemetryUpDownCounter for NoopUpDownCounter {
    fn add(&self, _: f64, _: Option<&SpanAttributes>) {}
}

impl TelemetryHistogram for NoopHistogram {
    fn record(&self, _: f64, _: Option<&SpanAttributes>, _: Option<&dyn TelemetryContext>) {}
}
