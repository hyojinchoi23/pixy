use std::num::NonZeroUsize;

use futures::{channel::oneshot, executor::block_on};
use pixy_telemetry::{
    AttributeEqualities, MetricKind, MetricQuery, SpanLink, SpanOptions, SpanStatus,
    TelemetryCarrier, TelemetryContextExt, TelemetryMetrics, TelemetryPropagation, TelemetryStore,
    TraceQuery,
};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{TestTime, attrs, okay, timed_recorder};

fn equalities(value: Value) -> AttributeEqualities {
    serde_json::from_value(value).unwrap()
}

#[test]
fn returns_only_settled_complete_detached_traces() {
    let recorder = timed_recorder(&TestTime::new(20_000.0, 0.0));
    let original = attrs(json!({"tags": ["original"]}));
    let options = SpanOptions {
        attributes: original.clone(),
        ..SpanOptions::new("root")
    };
    let (release, gate) = oneshot::channel();
    let active = recorder.start_span(options, |root| {
        root.add_event("event", original.clone());
        async move {
            gate.await.unwrap();
            root.start_span_sync(SpanOptions::new("child"), |_| okay(()))
                .await
                .unwrap();
            okay(())
        }
    });
    assert!(
        block_on(recorder.find_traces(TraceQuery::default()))
            .unwrap()
            .traces
            .is_empty()
    );
    assert!(block_on(recorder.get_trace("missing")).is_none());
    release.send(()).unwrap();
    block_on(active).unwrap();
    let mut trace = block_on(recorder.find_traces(TraceQuery::default()))
        .unwrap()
        .traces
        .remove(0);
    let child = trace
        .spans
        .iter()
        .find(|span| span.name == "child")
        .unwrap()
        .clone();
    let root = trace
        .spans
        .iter_mut()
        .find(|span| span.name == "root")
        .unwrap();
    let (scope, span_id) = root.id.split_once(':').unwrap();
    assert_eq!(scope.len(), 36);
    assert!(Uuid::parse_str(scope).is_ok());
    assert!(span_id.parse::<u64>().unwrap() > 0);
    assert_eq!(root.trace_id, root.id);
    assert!(root.parent_id.is_none());
    assert_eq!(child.parent_id.as_deref(), Some(root.id.as_str()));
    assert_eq!(child.trace_id, root.trace_id);
    assert_eq!(root.started_ms, 20_000.0);
    assert!(root.ended_ms >= root.started_ms);
    assert!(root.events[0].time_ms >= 0.0);
    root.attributes = attrs(json!({"tags": ["changed"]}));
    root.events[0].attributes = attrs(json!({"tags": ["changed"]}));
    let fresh = block_on(recorder.get_trace(&trace.trace_id)).unwrap();
    let root = fresh.spans.iter().find(|span| span.id == root.id).unwrap();
    assert_eq!(root.attributes, original);
    assert_eq!(root.events[0].attributes, original);
}

#[test]
fn filters_by_first_span_any_error_and_equalities_on_one_span() {
    let now = TestTime::new(10_000.0, 0.0);
    let recorder = timed_recorder(&now);
    let clock = &now;
    block_on(
        recorder.start_span(SpanOptions::new("old"), |root| async move {
            clock.set_wall(30_000.0);
            for (name, value) in [
                ("recent-child", json!({"left": 1})),
                ("split", json!({"right": 2})),
            ] {
                root.start_span_sync(
                    SpanOptions {
                        attributes: attrs(value),
                        ..SpanOptions::new(name)
                    },
                    |_| okay(()),
                )
                .await
                .unwrap();
            }
            okay(())
        }),
    )
    .unwrap();
    now.set_wall(20_000.0);
    block_on(
        recorder.start_span(SpanOptions::new("wanted"), |root| async move {
            clock.set_wall(20_001.0);
            let options = SpanOptions {
                attributes: attrs(
                    json!({"left": 1, "right": 2, "valid": true, "odd.\"key": "value"}),
                ),
                ..SpanOptions::new("failure")
            };
            root.start_span_sync(options, |child| {
                child.set_status(SpanStatus::Error { error: None });
                okay(())
            })
            .await
            .unwrap();
            okay(())
        }),
    )
    .unwrap();
    now.set_wall(40_000.0);
    block_on(recorder.start_span_sync(
        SpanOptions {
            attributes: attrs(json!({"valid": 1})),
            ..SpanOptions::new("new")
        },
        |_| okay(()),
    ))
    .unwrap();

    let names = |query| {
        block_on(recorder.find_traces(query))
            .unwrap()
            .traces
            .into_iter()
            .map(|trace| trace.spans[0].name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names(TraceQuery {
            name: Some("wanted".into()),
            attributes: Some(equalities(json!({"left": 1, "right": 2}))),
            errors: true,
            start_min: Some(20_000.0),
            start_max: Some(20_000.0),
            ..Default::default()
        }),
        ["wanted"]
    );
    assert!(
        names(TraceQuery {
            name: Some("failure".into()),
            ..Default::default()
        })
        .is_empty()
    );
    for (attributes, expected) in [
        (json!({"left": 1, "right": 2}), "wanted"),
        (json!({"valid": true, "odd.\"key": "value"}), "wanted"),
        (json!({"valid": 1}), "new"),
    ] {
        assert_eq!(
            names(TraceQuery {
                attributes: Some(equalities(attributes)),
                ..Default::default()
            }),
            [expected]
        );
    }
    assert_eq!(
        names(TraceQuery {
            errors: true,
            ..Default::default()
        }),
        ["wanted"]
    );
    assert_eq!(
        names(TraceQuery {
            start_min: Some(20_000.0),
            ..Default::default()
        }),
        ["new", "wanted"]
    );
    assert_eq!(
        names(TraceQuery {
            start_max: Some(10_000.0),
            ..Default::default()
        }),
        ["old"]
    );
}

#[test]
fn pages_complete_traces_without_duplicates_at_tied_starts() {
    let now = TestTime::new(20_000.0, 0.0);
    let recorder = timed_recorder(&now);
    let clock = &now;
    for index in 0..25 {
        let root_time = f64::from(index) * 20.0;
        now.set_wall(20_000.0);
        now.set_monotonic(root_time);
        let options = SpanOptions {
            attributes: attrs(json!({"index": index})),
            ..SpanOptions::new("root")
        };
        block_on(recorder.start_span(options, |root| async move {
            clock.set_wall(20_001.0);
            clock.set_monotonic(root_time + 1.0);
            root.start_span_sync(SpanOptions::new("child"), |_| okay(()))
                .await
                .unwrap();
            okay(())
        }))
        .unwrap();
    }
    let page = |query| block_on(recorder.find_traces(query)).unwrap();
    let first = page(TraceQuery::default());
    assert_eq!(first.traces.len(), 20);
    assert!(first.cursor.is_some());
    let rest = page(TraceQuery {
        cursor: first.cursor,
        ..Default::default()
    });
    assert_eq!(rest.traces.len(), 5);
    assert!(rest.cursor.is_none());
    let all = page(TraceQuery {
        limit: NonZeroUsize::new(100),
        ..Default::default()
    })
    .traces;
    assert_eq!(
        first
            .traces
            .into_iter()
            .chain(rest.traces)
            .collect::<Vec<_>>(),
        all
    );
    assert!(
        all.iter()
            .all(|trace| trace.spans.len() == 2 && trace.spans[0].started_ms == 20_000.0)
    );

    let mut ids = Vec::new();
    let mut cursor = None;
    for _ in 0..25 {
        let found = page(TraceQuery {
            name: Some("root".into()),
            limit: NonZeroUsize::new(3),
            cursor,
            ..Default::default()
        });
        ids.extend(found.traces.into_iter().map(|trace| trace.trace_id));
        cursor = found.cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert!(cursor.is_none());
    assert_eq!(
        ids,
        all.into_iter()
            .map(|trace| trace.trace_id)
            .collect::<Vec<_>>()
    );
}

#[test]
fn inherits_remote_trace_ids_and_keeps_parents_and_cross_trace_links() {
    let clock = TestTime::new(20_000.0, 0.0);
    let sender = timed_recorder(&clock);
    let receiver = timed_recorder(&clock);
    let carrier = block_on(sender.start_span_sync(SpanOptions::new("sender"), |span| {
        okay(sender.inject(&*span).unwrap())
    }))
    .unwrap();
    let sent = block_on(sender.find_traces(TraceQuery::default()))
        .unwrap()
        .traces
        .remove(0);
    assert!(
        block_on(receiver.find_traces(TraceQuery::default()))
            .unwrap()
            .traces
            .is_empty()
    );
    let wire = serde_json::to_value(&carrier).unwrap();
    let remote = receiver.extract_json(&wire);
    block_on(remote.start_span_sync(SpanOptions::new("receiver"), |_| okay(()))).unwrap();
    let reason = attrs(json!({"reason": "background"}));
    let options = SpanOptions {
        links: vec![SpanLink {
            context: remote,
            attributes: reason.clone(),
        }],
        ..SpanOptions::new("linked")
    };
    block_on(receiver.start_span_sync(options, |_| okay(()))).unwrap();

    let continued = block_on(receiver.get_trace(&sent.trace_id)).unwrap();
    assert_eq!(continued.spans.len(), 1);
    let child = &continued.spans[0];
    assert_eq!(child.trace_id, sent.trace_id);
    assert_eq!(child.parent_id.as_deref(), Some(sent.spans[0].id.as_str()));
    assert_eq!(child.name, "receiver");
    assert_ne!(child.id, sent.spans[0].id);
    let linked = block_on(receiver.find_traces(TraceQuery {
        name: Some("linked".into()),
        ..Default::default()
    }))
    .unwrap()
    .traces
    .remove(0);
    assert_ne!(linked.trace_id, sent.trace_id);
    assert_eq!(
        linked.spans[0].links,
        [pixy_telemetry::StoredLink {
            trace_id: sent.trace_id,
            span_id: sent.spans[0].id.clone(),
            attributes: Some(reason),
        }]
    );

    for key in carrier.keys() {
        let mut incomplete = wire.clone();
        incomplete.as_object_mut().unwrap().shift_remove(key);
        let mut non_string = wire.clone();
        non_string[key] = json!(42);
        for invalid in [incomplete, non_string] {
            block_on(
                receiver
                    .extract_json(&invalid)
                    .start_span_sync(SpanOptions::new("fallback"), |_| okay(())),
            )
            .unwrap();
        }
    }
    let fallbacks = block_on(receiver.find_traces(TraceQuery {
        name: Some("fallback".into()),
        ..Default::default()
    }))
    .unwrap()
    .traces;
    assert_eq!(fallbacks.len(), carrier.len() * 2);
    assert!(
        fallbacks
            .iter()
            .all(|trace| trace.spans[0].parent_id.is_none() && trace.trace_id == trace.spans[0].id)
    );
}

#[test]
fn accepts_opaque_external_identifiers() {
    let recorder = timed_recorder(&TestTime::new(20_000.0, 0.0));
    let carrier = block_on(
        recorder.start_span_sync(SpanOptions::new("source"), |span| {
            okay(recorder.inject(&*span).unwrap())
        }),
    )
    .unwrap();
    let external: TelemetryCarrier = carrier
        .keys()
        .map(|key| (key.clone(), format!("external-{key}")))
        .collect();
    let parent = recorder.extract(Some(&external));
    assert_eq!(recorder.inject(&*parent).as_ref(), Some(&external));
    block_on(parent.start_span_sync(SpanOptions::new("continued"), |_| okay(()))).unwrap();
    let trace = block_on(recorder.find_traces(TraceQuery {
        name: Some("continued".into()),
        ..Default::default()
    }))
    .unwrap()
    .traces
    .remove(0);
    assert!(trace.trace_id.starts_with("external-"));
    assert!(
        trace.spans[0]
            .parent_id
            .as_ref()
            .unwrap()
            .starts_with("external-")
    );
}

#[test]
fn filters_metrics_by_name_inclusive_interval_and_typed_equalities() {
    let now = TestTime::new(20_001.0, 0.0);
    let recorder = timed_recorder(&now);
    let options = pixy_telemetry::InstrumentOptions {
        unit: Some("By".into()),
        ..Default::default()
    };
    let counter = recorder.counter("hits", Some(&options));
    let matching = attrs(json!({"method": "read", "valid": true}));
    counter.add(2.0, Some(&matching));
    counter.add(3.0, Some(&attrs(json!({"valid": true, "method": "read"}))));
    counter.add(11.0, Some(&attrs(json!({"method": "write", "valid": 1}))));
    recorder.counter("other", None).add(100.0, Some(&matching));
    now.set_wall(30_001.0);
    counter.add(7.0, Some(&matching));
    now.set_wall(40_001.0);

    let query = MetricQuery {
        start_min: Some(20_000.0),
        start_max: Some(20_000.0),
        attributes: equalities(json!({"method": "read", "valid": true})),
        ..MetricQuery::new("hits")
    };
    let rows = |query| block_on(recorder.find_metrics(query));
    let mut selected = rows(query.clone());
    assert_eq!(selected.iter().map(|row| row.count).sum::<u64>(), 2);
    assert_eq!(selected.iter().map(|row| row.sum).sum::<f64>(), 5.0);
    assert_eq!(
        selected.iter().map(|row| row.min).reduce(f64::min),
        Some(2.0)
    );
    assert_eq!(
        selected.iter().map(|row| row.max).reduce(f64::max),
        Some(3.0)
    );
    assert!(selected.iter().all(|row| row.kind == MetricKind::Counter
        && row.unit.as_deref() == Some("By")
        && row.interval_ms == 20_000.0));
    selected[0].attributes = attrs(json!({"method": "changed"}));
    assert_eq!(rows(query)[0].attributes, matching);
    assert!(rows(MetricQuery::new("missing")).is_empty());
    assert_eq!(
        rows(MetricQuery {
            attributes: equalities(json!({"valid": 1})),
            ..MetricQuery::new("hits")
        })
        .iter()
        .map(|row| row.sum)
        .sum::<f64>(),
        11.0
    );
    assert_eq!(
        rows(MetricQuery {
            start_min: Some(30_000.0),
            ..MetricQuery::new("hits")
        })
        .iter()
        .map(|row| row.sum)
        .sum::<f64>(),
        7.0
    );
}
