use crate::{attributes, callback};

use std::ptr;

use attributes::attrs;
use callback::okay;
use futures::executor::block_on;
use pixy_identity::SESSION_MEMORY_SPAN;
use pixy_telemetry::{
    HistogramOptions, InMemoryTelemetryContext, InstrumentOptions, MetricKind,
    NOOP_TELEMETRY_CONTEXT, NOOP_TELEMETRY_METRICS, SpanOptions, TelemetryContextExt,
    TelemetryMetrics, TelemetrySchemaDefinition, create_typed_metrics,
};
use serde_json::json;

#[test]
fn binds_schema_names_kinds_metadata_and_measurement_attributes() {
    let schemas = serde_json::from_value::<Vec<TelemetrySchemaDefinition>>(json!([
        {"version": 1, "spans": {}, "metrics": {
            "network.bytes": {
                "kind": "counter", "description": "Encoded bytes", "unit": "By", "attributes": {
                    "direction": {"type": "string", "values": ["in", "out"], "required": true, "description": "Direction", "cardinality": "low"}
                }
            },
            "network.active": {"kind": "upDownCounter", "description": "Open links", "attributes": {}}
        }},
        {"version": 1, "spans": {}, "metrics": {
            "call.duration": {
                "kind": "histogram", "description": "Call duration", "unit": "ms", "boundaries": [1, 10, 100],
                "attributes": {"method": {"type": "string", "required": false, "description": "Method"}}
            }
        }}
    ])).unwrap();
    let adapter = InMemoryTelemetryContext::new();
    let metrics = create_typed_metrics(&adapter, &schemas);
    metrics
        .counter("network.bytes")
        .add(128.0, Some(&attrs(json!({"direction": "out"}))));
    metrics.up_down_counter("network.active").add(1.0, None);
    metrics.up_down_counter("network.active").add(-1.0, None);
    block_on(
        adapter.start_span_sync(SpanOptions::new("request"), |span| {
            let histogram = metrics.histogram("call.duration");
            histogram.record(12.0, Some(&attrs(json!({"method": "read"}))), Some(&*span));
            histogram.record(13.0, None, None);
            histogram.record(14.0, None, Some(&*span));
            okay(())
        }),
    )
    .unwrap();

    let measurements = adapter.get_metrics();
    assert_eq!(
        measurements
            .iter()
            .map(|m| (m.kind, m.name.as_str(), m.value))
            .collect::<Vec<_>>(),
        [
            (MetricKind::Counter, "network.bytes", 128.0),
            (MetricKind::UpDownCounter, "network.active", 1.0),
            (MetricKind::UpDownCounter, "network.active", -1.0),
            (MetricKind::Histogram, "call.duration", 12.0),
            (MetricKind::Histogram, "call.duration", 13.0),
            (MetricKind::Histogram, "call.duration", 14.0),
        ]
    );
    assert_eq!(
        measurements[0].description.as_deref(),
        Some("Encoded bytes")
    );
    assert_eq!(measurements[0].unit.as_deref(), Some("By"));
    assert_eq!(
        measurements[0].attributes,
        attrs(json!({"direction": "out"}))
    );
    assert_eq!(measurements[3].boundaries, Some(vec![1.0, 10.0, 100.0]));
    assert_eq!(measurements[3].attributes, attrs(json!({"method": "read"})));
    let spans = adapter.get_spans();
    assert_eq!(measurements[3].context.as_ref(), Some(&spans[0].context));
    assert_eq!(measurements[4].context, None);
    assert_eq!(measurements[5].context.as_ref(), Some(&spans[0].context));
    assert!(serde_json::to_string(&schemas[0]).is_ok());
}

#[test]
fn records_histogram_with_declared_required_attributes() {
    let schema: TelemetrySchemaDefinition = serde_json::from_value(json!({
        "version": 1, "spans": {}, "metrics": {"required": {
            "kind": "histogram", "description": "Required tag",
            "attributes": {"cache": {"type": "boolean", "required": true, "description": "Cache hit"}}
        }}
    })).unwrap();
    let recorder = InMemoryTelemetryContext::new();
    let schemas = [schema];
    let metrics = create_typed_metrics(&recorder, &schemas);
    metrics
        .histogram("required")
        .record(1.0, Some(&attrs(json!({"cache": true}))), None);
    assert_eq!(
        recorder.get_metrics()[0].attributes,
        attrs(json!({"cache": true}))
    );
}

#[test]
fn detaches_measurement_snapshots() {
    let recorder = InMemoryTelemetryContext::new();
    let histogram = recorder.histogram(
        "duration",
        Some(&HistogramOptions {
            boundaries: Some(vec![1.0, 2.0]),
            ..Default::default()
        }),
    );
    block_on(
        recorder.start_span_sync(SpanOptions::new("request"), |span| {
            histogram.record(
                1.0,
                Some(&attrs(json!({"tags": ["original"]}))),
                Some(&*span),
            );
            okay(())
        }),
    )
    .unwrap();
    let mut detached = recorder.get_metrics().remove(0);
    detached.boundaries.as_mut().unwrap().push(3.0);
    detached.attributes = attrs(json!({"tags": ["mutated"]}));
    detached
        .context
        .as_mut()
        .unwrap()
        .insert(SESSION_MEMORY_SPAN.into(), "999".into());
    let fresh = recorder.get_metrics().remove(0);
    assert_eq!(fresh.boundaries, Some(vec![1.0, 2.0]));
    assert_eq!(fresh.attributes, attrs(json!({"tags": ["original"]})));
    assert_eq!(fresh.context, Some(recorder.get_spans().remove(0).context));
}

#[test]
fn shares_immutable_noop_instruments() {
    let options = InstrumentOptions {
        unit: Some("By".into()),
        ..Default::default()
    };
    let histogram_options = HistogramOptions {
        instrument: options.clone(),
        boundaries: None,
    };
    let attributes = attrs(json!({"direction": "out"}));
    let counter = NOOP_TELEMETRY_METRICS.counter("bytes", Some(&options));
    let active = NOOP_TELEMETRY_METRICS.up_down_counter("active", Some(&options));
    let histogram = NOOP_TELEMETRY_METRICS.histogram("duration", Some(&histogram_options));
    assert!(ptr::addr_eq(
        &*counter,
        &*NOOP_TELEMETRY_METRICS.counter("other", None)
    ));
    assert!(ptr::addr_eq(
        &*active,
        &*NOOP_TELEMETRY_METRICS.up_down_counter("other", None)
    ));
    assert!(ptr::addr_eq(
        &*histogram,
        &*NOOP_TELEMETRY_METRICS.histogram("other", None)
    ));
    counter.add(1.0, Some(&attributes));
    active.add(-1.0, Some(&attributes));
    histogram.record(1.0, Some(&attributes), Some(&NOOP_TELEMETRY_CONTEXT));
}
