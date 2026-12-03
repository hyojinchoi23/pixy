use crate::{attributes, callback};

use std::cell::Cell;
use std::future::ready;
use std::ptr;
use std::sync::Arc;

use attributes::attrs;
use callback::okay;
use futures::executor::block_on;
use pixy_telemetry::{
    InMemoryTelemetryContext, NOOP_TELEMETRY_CONTEXT, NOOP_TELEMETRY_METRICS,
    NOOP_TELEMETRY_PROPAGATION, SpanError, SpanFailure, SpanLink, SpanOptions, SpanStatus,
    TelemetryContext, TelemetryContextExt, TelemetryMetrics, TelemetryPropagation,
    TelemetrySchemaDefinition, create_typed_span_starter, define_telemetry_schema,
};
use serde_json::json;

#[test]
fn preserves_serializable_definitions() {
    let definition = json!({
        "version": 1,
        "spans": {
            "operation": {
                "description": "Test operation",
                "parents": {"kind": "any"},
                "startAttributes": {"kind": {"type": "string", "required": true, "values": ["read", "write"], "description": "Kind"}},
                "endAttributes": {},
                "events": {"result": {"description": "Result", "attributes": {
                    "outcome": {"type": "string", "required": true, "values": ["ok", "error"], "description": "Outcome"}
                }}},
                "status": {"default": "ok", "errorWhen": "The operation fails"}
            }
        }
    });
    let schema = define_telemetry_schema(&definition);
    assert!(ptr::eq(schema, &definition));
    assert_eq!(serde_json::to_value(schema).unwrap(), definition);
    let schema: TelemetrySchemaDefinition = serde_json::from_value(definition.clone()).unwrap();
    assert_eq!(
        schema.spans["operation"].events.as_ref().unwrap()["result"].description,
        "Result"
    );
    let serialized = serde_json::to_string(&schema).unwrap();
    assert_eq!(
        serde_json::from_str::<TelemetrySchemaDefinition>(&serialized).unwrap(),
        schema
    );
}

#[test]
fn binds_child_span_starters_to_parents_across_schemas() {
    let schemas = serde_json::from_value::<Vec<TelemetrySchemaDefinition>>(json!([
        {"version": 1, "spans": {"operation": {
            "description": "Operation", "parents": {"kind": "root_or_external"},
            "startAttributes": {"kind": {"type": "string", "required": true, "values": ["read", "write"], "description": "Kind"}},
            "endAttributes": {}, "status": {"default": "ok", "errorWhen": "The operation fails"}
        }}},
        {"version": 3, "spans": {"request": {
            "description": "Request", "parents": {"kind": "spans", "spans": ["operation"]},
            "startAttributes": {"provider": {"type": "string", "required": true, "description": "Provider"}},
            "endAttributes": {"response": {"type": "string", "description": "Response kind"}},
            "status": {"default": "ok", "errorWhen": "The request fails"}
        }}}
    ])).unwrap();
    let recorder = InMemoryTelemetryContext::new();
    let start = create_typed_span_starter(&recorder, &schemas);
    let result = block_on(start.start_span(
        "operation",
        attrs(json!({"kind": "read"})),
        |_, child| async move {
            let value = child
                .start_span(
                    "request",
                    attrs(json!({"provider": "example"})),
                    |request, _| {
                        request.set_attributes(attrs(json!({"response": "cached"})));
                        ready(okay(42))
                    },
                )
                .await
                .unwrap();
            okay(value)
        },
    ));
    assert_eq!(result, Ok(42));
    let spans = recorder.get_spans();
    assert_eq!(spans[0].name, "operation");
    assert_eq!(spans[0].parent_id, None);
    assert_eq!(spans[1].name, "request");
    assert_eq!(spans[1].parent_id, Some(spans[0].id as f64));
    assert_eq!(
        spans[1].attributes,
        attrs(json!({"provider": "example", "response": "cached"}))
    );

    let sync = Arc::new("sync");
    let operation = start.start_span("operation", attrs(json!({"kind": "write"})), |_, _| {
        ready(Err::<(), _>(SpanFailure::new(Arc::clone(&sync))))
    });
    assert!(Arc::ptr_eq(&block_on(operation).unwrap_err(), &sync));
    let async_error = Arc::new("async");
    let value = Arc::clone(&async_error);
    let operation = start.start_span(
        "request",
        attrs(json!({"provider": "example"})),
        |_, _| async move { Err::<(), _>(SpanFailure::new(value)) },
    );
    assert!(Arc::ptr_eq(&block_on(operation).unwrap_err(), &async_error));
}

#[test]
fn noop_admits_synchronously_and_reuses_inert_span() {
    let admitted = Cell::new(false);
    let result = NOOP_TELEMETRY_CONTEXT.start_span(SpanOptions::new("first"), |span| {
        admitted.set(true);
        async move {
            let child = span
                .start_span_sync(SpanOptions::new("child"), okay)
                .await
                .unwrap();
            assert!(ptr::addr_eq(&*span, &*child));
            assert!(ptr::addr_eq(
                span.metrics().unwrap(),
                &NOOP_TELEMETRY_METRICS as &dyn TelemetryMetrics
            ));
            assert!(ptr::addr_eq(
                span.propagation().unwrap(),
                &NOOP_TELEMETRY_PROPAGATION as &dyn TelemetryPropagation
            ));
            okay(42)
        }
    });
    assert!(admitted.get());
    assert_eq!(block_on(result), Ok(42));
    assert!(ptr::addr_eq(
        NOOP_TELEMETRY_CONTEXT.metrics().unwrap(),
        &NOOP_TELEMETRY_METRICS as &dyn TelemetryMetrics
    ));
    assert!(ptr::addr_eq(
        NOOP_TELEMETRY_CONTEXT.propagation().unwrap(),
        &NOOP_TELEMETRY_PROPAGATION as &dyn TelemetryPropagation
    ));
}

#[test]
fn noop_preserves_sync_and_async_rejection_values() {
    let sync = Arc::new("sync");
    let async_error = Arc::new("async");
    let operation = NOOP_TELEMETRY_CONTEXT.start_span_sync(SpanOptions::new("sync"), |_| {
        Err::<(), _>(SpanFailure::new(Arc::clone(&sync)))
    });
    assert!(Arc::ptr_eq(&block_on(operation).unwrap_err(), &sync));
    let value = Arc::clone(&async_error);
    let operation = NOOP_TELEMETRY_CONTEXT.start_span(SpanOptions::new("async"), |_| async move {
        Err::<(), _>(SpanFailure::new(value))
    });
    assert!(Arc::ptr_eq(&block_on(operation).unwrap_err(), &async_error));
}

#[test]
fn noop_ignores_recording_payloads() {
    let options = SpanOptions {
        attributes: attrs(json!({"kind": "test"})),
        ..SpanOptions::new("operation")
    };
    let result = block_on(NOOP_TELEMETRY_CONTEXT.start_span_sync(options, |span| {
        span.add_event("event", attrs(json!({"count": 1})));
        span.set_attributes(attrs(json!({"complete": true})));
        span.set_status(SpanStatus::Error {
            error: Some(SpanError {
                name: "Expected".into(),
                message: "test".into(),
            }),
        });
        span.add_link(SpanLink::new(span.clone()));
        okay(42)
    }));
    assert_eq!(result, Ok(42));
}
