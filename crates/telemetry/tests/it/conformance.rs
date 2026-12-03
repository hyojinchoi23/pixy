use crate::{attributes, callback};

use std::rc::Rc;

use attributes::attrs;
use callback::okay;
use futures::{FutureExt, executor::block_on, future::LocalBoxFuture};
use pixy_telemetry::testing::{TelemetryAdapterFixture, create_telemetry_adapter_conformance};
use pixy_telemetry::{
    InMemoryTelemetryContext, RecordedTelemetryMeasurement, RecordedTelemetrySpan, SpanOptions,
    TelemetryContext, TelemetryContextExt, TelemetryMetrics, TelemetryPropagation,
};
use serde_json::json;

struct Fixture(InMemoryTelemetryContext);

impl TelemetryAdapterFixture for Fixture {
    fn context(&self) -> &dyn TelemetryContext {
        &self.0
    }
    fn metrics(&self) -> Option<&dyn TelemetryMetrics> {
        self.0.metrics()
    }
    fn propagation(&self) -> Option<&dyn TelemetryPropagation> {
        self.0.propagation()
    }

    fn get_metrics(&self) -> Option<LocalBoxFuture<'_, Vec<RecordedTelemetryMeasurement>>> {
        Some(async { self.0.get_metrics() }.boxed_local())
    }

    fn get_spans(&self) -> LocalBoxFuture<'_, Vec<RecordedTelemetrySpan>> {
        async { self.0.get_spans() }.boxed_local()
    }
}

fn run(group: &str, name: &str) {
    let cases = create_telemetry_adapter_conformance(Rc::new(|| {
        async {
            Box::new(Fixture(InMemoryTelemetryContext::new())) as Box<dyn TelemetryAdapterFixture>
        }
        .boxed_local()
    }));
    let case = cases
        .iter()
        .find(|case| case.group == group && case.name == name)
        .expect("conformance case");
    block_on(case.run());
}

#[test]
fn detaches_snapshots_from_mutable_recording_state() {
    let context = InMemoryTelemetryContext::new();
    let tags = attrs(json!({"tags": ["initial"]}));
    let event = attrs(json!({"value": 1}));
    let options = SpanOptions {
        attributes: tags.clone(),
        ..SpanOptions::new("snapshot")
    };
    block_on(context.start_span_sync(options, |span| {
        span.add_event("event", event.clone());
        let open = context.get_spans().remove(0);
        assert!(!open.settled);
        assert_eq!(open.end_sequence, None);
        okay(())
    }))
    .unwrap();
    let mut first = context.get_spans().remove(0);
    assert!(first.settled);
    assert_eq!(first.end_sequence, Some(1));
    first.attributes = attrs(json!({"tags": ["mutated"]}));
    first.events[0].attributes = attrs(json!({"value": 2}));
    let second = context.get_spans().remove(0);
    assert_eq!(second.attributes, tags);
    assert_eq!(second.events[0].name, "event");
    assert_eq!(second.events[0].attributes, event);
}

#[test]
fn capabilities() {
    run(
        "capabilities",
        "carries adapter capabilities through contexts and spans",
    );
}

#[test]
fn ordered_measurements() {
    run(
        "metrics",
        "records ordered measurements and optional histogram exemplars",
    );
}

#[test]
fn copies_instrument_metadata() {
    run(
        "metrics",
        "copies instrument metadata and measurement attributes",
    );
}

#[test]
fn initial_and_late_links() {
    run(
        "links",
        "records initial and late links without changing parents",
    );
}

#[test]
fn ignores_post_settlement_links() {
    run("links", "ignores links added after source settlement");
}

#[test]
fn json_parent_identity() {
    run(
        "propagation",
        "roundtrips parent identity through JSON without retaining the carrier",
    );
}

#[test]
fn unknown_carriers() {
    run(
        "propagation",
        "absent and unknown carriers produce recorded roots",
    );
}

#[test]
fn multiple_hops() {
    run(
        "propagation",
        "propagates across fresh adapters and multiple hops",
    );
}

#[test]
fn synchronous_admission() {
    run(
        "callback lifecycle",
        "admits once synchronously and preserves the result",
    );
}

#[test]
fn rejection_values() {
    run(
        "callback lifecycle",
        "preserves synchronous and asynchronous rejection values",
    );
}

#[test]
fn explicit_status() {
    run(
        "status",
        "uses last explicit status without automatic overwrite",
    );
}

#[test]
fn merges_attributes() {
    run("recording", "merges attributes and records ordered events");
}

#[test]
fn inert_after_settlement() {
    run("recording", "makes calls after settlement inert");
}

#[test]
fn nested_and_concurrent_children() {
    run(
        "parentage",
        "records nested and concurrent child relationships",
    );
}
