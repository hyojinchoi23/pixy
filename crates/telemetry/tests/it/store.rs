use crate::{attributes, callback};
#[path = "store_conformance/mod.rs"]
mod store_conformance;

use std::sync::Arc;

use attributes::attrs;
use callback::okay;
use futures::executor::block_on;
use parking_lot::Mutex;
use pixy_identity::SESSION_MEMORY_TRACE;
use pixy_telemetry::{
    InMemoryTelemetryContext, MetricQuery, SpanError, SpanLink, SpanOptions, SpanStatus,
    StoredEvent, StoredSpan, StoredTrace, TelemetryClock, TelemetryContextExt, TelemetryMetrics,
    TelemetryStore, TelemetryTimeSource, TraceQuery, telemetry_now,
};
use serde_json::json;

#[derive(Clone)]
struct TestTime(Arc<Mutex<(f64, f64)>>);

impl TestTime {
    fn new(wall: f64, monotonic: f64) -> Self {
        Self(Arc::new(Mutex::new((wall, monotonic))))
    }
    fn set_wall(&self, wall: f64) {
        self.0.lock().0 = wall;
    }
    fn set_monotonic(&self, monotonic: f64) {
        self.0.lock().1 = monotonic;
    }
}

impl TelemetryTimeSource for TestTime {
    fn wall_ms(&self) -> f64 {
        self.0.lock().0
    }
    fn monotonic_ms(&self) -> f64 {
        self.0.lock().1
    }
}

fn timed_recorder(time: &TestTime) -> InMemoryTelemetryContext {
    InMemoryTelemetryContext::with_clock(Arc::new(TelemetryClock::new(time.clone())))
}

#[test]
fn records_wall_clock_boundaries_and_relative_event_times() {
    let source = TestTime::new(1000.0, 100.0);
    let recorder = timed_recorder(&source);
    block_on(recorder.start_span_sync(SpanOptions::new("timed"), |span| {
        source.set_monotonic(110.0);
        span.add_event("event", attrs(json!({"count": 1})));
        source.set_monotonic(125.0);
        okay(())
    }))
    .unwrap();
    let raw = recorder.get_spans();
    let id = raw[0].context[SESSION_MEMORY_TRACE].clone();
    assert_eq!(
        block_on(recorder.get_trace(&id)),
        Some(StoredTrace {
            trace_id: id.clone(),
            spans: vec![StoredSpan {
                id: id.clone(),
                trace_id: id,
                parent_id: None,
                name: "timed".into(),
                started_ms: 1000.0,
                ended_ms: 1025.0,
                attributes: Default::default(),
                events: vec![StoredEvent {
                    name: "event".into(),
                    time_ms: 10.0,
                    attributes: attrs(json!({"count": 1}))
                }],
                links: Vec::new(),
                status: SpanStatus::Ok,
            }],
        })
    );
    let normalized = serde_json::to_value(&raw[0]).unwrap();
    assert_eq!(
        serde_json::from_value::<Vec<pixy_telemetry::RecordedTelemetryEvent>>(
            normalized["events"].clone()
        )
        .unwrap(),
        [pixy_telemetry::RecordedTelemetryEvent {
            name: "event".into(),
            attributes: attrs(json!({"count": 1}))
        },]
    );
    assert!(normalized.get("startedMs").is_none());
    assert!(normalized["events"][0].get("timeMs").is_none());
}

#[test]
fn stamps_span_starts_in_microsecond_order() {
    let source = TestTime::new(1000.0, 100.0);
    let recorder = timed_recorder(&source);
    for (name, end) in [("first", 100.25), ("second", 100.5)] {
        block_on(recorder.start_span_sync(SpanOptions::new(name), |_| {
            source.set_monotonic(end);
            okay(())
        }))
        .unwrap();
    }
    let page = block_on(recorder.find_traces(TraceQuery::default())).unwrap();
    assert_eq!(
        page.traces
            .iter()
            .flat_map(|trace| &trace.spans)
            .map(|span| { (span.name.as_str(), span.started_ms, span.ended_ms) })
            .collect::<Vec<_>>(),
        [("second", 1000.25, 1000.5), ("first", 1000.0, 1000.25)]
    );
}

#[test]
fn maps_measurements_to_count_one_rows_without_exposing_private_timing() {
    let recorder = timed_recorder(&TestTime::new(20_001.0, 0.0));
    let counter = recorder.counter("calls", None);
    counter.add(2.0, None);
    counter.add(3.0, None);
    let rows = block_on(recorder.find_metrics(MetricQuery::new("calls")));
    assert_eq!(
        rows.iter()
            .map(|row| (row.interval_ms, row.count, row.sum))
            .collect::<Vec<_>>(),
        [(20_000.0, 1, 2.0), (20_000.0, 1, 3.0)]
    );
    assert_eq!(
        serde_json::to_value(recorder.get_metrics()).unwrap(),
        json!([
            {"kind": "counter", "name": "calls", "value": 2.0, "attributes": {}, "context": null},
            {"kind": "counter", "name": "calls", "value": 3.0, "attributes": {}, "context": null}
        ])
    );
}

#[test]
fn detaches_link_attributes_and_error_details() {
    let recorder = InMemoryTelemetryContext::new();
    let target = block_on(recorder.start_span_sync(SpanOptions::new("target"), okay)).unwrap();
    let options = SpanOptions {
        links: vec![SpanLink {
            context: target.into(),
            attributes: attrs(json!({"tags": ["original"]})),
        }],
        ..SpanOptions::new("source")
    };
    let status = SpanStatus::Error {
        error: Some(SpanError {
            name: "Expected".into(),
            message: "original".into(),
        }),
    };
    block_on(recorder.start_span_sync(options, |span| {
        span.set_status(status.clone());
        okay(())
    }))
    .unwrap();
    let mut trace = block_on(recorder.find_traces(TraceQuery {
        name: Some("source".into()),
        ..Default::default()
    }))
    .unwrap()
    .traces
    .remove(0);
    trace.spans[0].links[0].attributes = Some(attrs(json!({"tags": ["changed"]})));
    let SpanStatus::Error { error: Some(error) } = &mut trace.spans[0].status else {
        panic!("missing error")
    };
    error.message = "changed".into();
    let fresh = block_on(recorder.get_trace(&trace.trace_id))
        .unwrap()
        .spans
        .remove(0);
    assert_eq!(
        fresh.links[0].attributes,
        Some(attrs(json!({"tags": ["original"]})))
    );
    assert_eq!(fresh.status, status);
}

#[test]
fn counts_submillisecond_monotonic_steps() {
    let source = TestTime::new(50_000.0, 1000.25);
    let clock = TelemetryClock::new(source.clone());
    let first = telemetry_now(&clock);
    source.set_monotonic(1000.2504);
    assert_eq!(telemetry_now(&clock), first);
    source.set_monotonic(1000.7512);
    let now = telemetry_now(&clock);
    assert!(((now - first) - 0.501).abs() < 0.000_001);
    assert_eq!((now * 1000.0).fract(), 0.0);
}

#[test]
fn follows_wall_clock_steps_past_ten_milliseconds() {
    let source = TestTime::new(80_000.0, 1000.0);
    let clock = TelemetryClock::new(source.clone());
    assert_eq!(telemetry_now(&clock), 80_000.0);
    source.set_monotonic(1003.5);
    source.set_wall(80_005.0);
    assert_eq!(telemetry_now(&clock), 80_003.5);
    source.set_monotonic(1004.0);
    source.set_wall(3_650_004.0);
    assert_eq!(telemetry_now(&clock), 3_650_004.0);
    source.set_monotonic(1004.125);
    assert_eq!(telemetry_now(&clock), 3_650_004.125);
}
