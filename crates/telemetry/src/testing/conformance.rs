use std::cell::Cell;
use std::future::ready;
use std::ptr;
use std::sync::Arc;

use futures::{FutureExt, channel::oneshot, join};

use super::types::using_fixture;
use super::{TelemetryAdapterConformanceCase, TelemetryAdapterFixtureFactory};
use crate::{
    AttributeValue, HistogramOptions, InstrumentOptions, MetricKind, NOOP_TELEMETRY_CONTEXT,
    RecordedTelemetrySpan, SpanAttributes, SpanError, SpanFailure, SpanLink, SpanOptions,
    SpanStatus, TelemetryCarrier, TelemetryContext, TelemetryContextExt, TelemetryHandle,
};

fn okay<T>(value: T) -> Result<T, SpanFailure<()>> {
    Ok(value)
}

fn attrs<const N: usize>(entries: [(&str, AttributeValue); N]) -> SpanAttributes {
    entries
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value))
        .collect()
}

fn string(value: &str) -> AttributeValue {
    AttributeValue::String(value.to_owned())
}

fn find_span<'a>(spans: &'a [RecordedTelemetrySpan], name: &str) -> &'a RecordedTelemetrySpan {
    spans
        .iter()
        .find(|span| span.name == name)
        .unwrap_or_else(|| panic!("Expected recorded span {name}"))
}

fn same_capability<T: ?Sized>(left: Option<&T>, right: Option<&T>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => ptr::addr_eq(left, right),
        (None, None) => true,
        _ => false,
    }
}

fn json_roundtrip(carrier: &TelemetryCarrier) -> TelemetryCarrier {
    serde_json::from_str(&serde_json::to_string(carrier).expect("serialize carrier"))
        .expect("deserialize carrier")
}

/// Creates runner-independent cases for the callback telemetry adapter contract.
pub fn create_telemetry_adapter_conformance(
    factory: TelemetryAdapterFixtureFactory,
) -> Vec<TelemetryAdapterConformanceCase> {
    macro_rules! case {
        ($group:literal, $name:literal, |$fixture:ident, $case_factory:ident| $body:block) => {
            TelemetryAdapterConformanceCase {
                group: $group,
                name: $name,
                factory: factory.clone(),
                test: |$fixture, $case_factory| async move $body.boxed_local(),
            }
        };
    }

    vec![
        case!(
            "capabilities",
            "carries adapter capabilities through contexts and spans",
            |fixture, _factory| {
                let context = fixture.context();
                let metrics = fixture.metrics().or_else(|| context.metrics());
                let propagation = fixture.propagation().or_else(|| context.propagation());
                let assert_capabilities = |context: &dyn TelemetryContext| {
                    assert!(same_capability(context.metrics(), metrics));
                    assert!(same_capability(context.propagation(), propagation));
                };
                assert_capabilities(context);
                let settled = context
                    .start_span(SpanOptions::new("capabilities"), |span| async move {
                        assert_capabilities(&*span);
                        span.start_span_sync(SpanOptions::new("capabilities.child"), |child| {
                            assert_capabilities(&*child);
                            okay(())
                        })
                        .await
                        .unwrap();
                        if let Some(propagation) = propagation {
                            let parent = propagation.extract(propagation.inject(&*span).as_ref());
                            assert_capabilities(&*parent);
                            parent
                                .start_span_sync(
                                    SpanOptions::new("capabilities.extracted"),
                                    |child| {
                                        assert_capabilities(&*child);
                                        okay(())
                                    },
                                )
                                .await
                                .unwrap();
                        }
                        okay(span)
                    })
                    .await
                    .unwrap();
                settled
                    .start_span_sync(SpanOptions::new("capabilities.inert"), |span| {
                        assert_capabilities(&*span);
                        okay(())
                    })
                    .await
                    .unwrap();
            }
        ),
        case!(
            "metrics",
            "records ordered measurements and optional histogram exemplars",
            |fixture, _factory| {
                let Some(metrics) = fixture.metrics() else {
                    return;
                };
                metrics
                    .counter(
                        "bytes",
                        Some(&InstrumentOptions {
                            description: Some("Encoded bytes".into()),
                            unit: Some("By".into()),
                        }),
                    )
                    .add(12.0, Some(&attrs([("direction", string("out"))])));
                let active = metrics.up_down_counter("active", None);
                active.add(1.0, None);
                active.add(-1.0, None);
                let histogram = metrics.histogram(
                    "duration",
                    Some(&HistogramOptions {
                        instrument: InstrumentOptions {
                            description: None,
                            unit: Some("ms".into()),
                        },
                        boundaries: Some(vec![1.0, 10.0]),
                    }),
                );
                fixture
                    .context()
                    .start_span_sync(SpanOptions::new("measured"), |span| {
                        histogram.record(
                            5.0,
                            Some(&attrs([("method", string("read"))])),
                            Some(&*span),
                        );
                        okay(())
                    })
                    .await
                    .unwrap();
                let measurements = fixture
                    .get_metrics()
                    .expect("Metrics fixtures require a normalized measurement reader")
                    .await;
                assert_eq!(
                    measurements
                        .iter()
                        .map(|m| (m.kind, m.name.as_str(), m.value))
                        .collect::<Vec<_>>(),
                    [
                        (MetricKind::Counter, "bytes", 12.0),
                        (MetricKind::UpDownCounter, "active", 1.0),
                        (MetricKind::UpDownCounter, "active", -1.0),
                        (MetricKind::Histogram, "duration", 5.0),
                    ]
                );
                assert_eq!(
                    measurements[0].attributes,
                    attrs([("direction", string("out"))])
                );
                assert_eq!(
                    measurements[0].description.as_deref(),
                    Some("Encoded bytes")
                );
                assert_eq!(measurements[0].unit.as_deref(), Some("By"));
                assert_eq!(measurements[3].boundaries, Some(vec![1.0, 10.0]));
                assert_eq!(
                    measurements[3].context.as_ref(),
                    Some(&find_span(&fixture.get_spans().await, "measured").context)
                );
            }
        ),
        case!(
            "metrics",
            "copies instrument metadata and measurement attributes",
            |fixture, _factory| {
                let Some(metrics) = fixture.metrics() else {
                    return;
                };
                let mut options = HistogramOptions {
                    instrument: InstrumentOptions {
                        description: Some("Original".into()),
                        unit: None,
                    },
                    boundaries: Some(vec![1.0, 10.0]),
                };
                let histogram = metrics.histogram("snapshot", Some(&options));
                options.boundaries.as_mut().unwrap().push(100.0);
                options.instrument.description = Some("Changed".into());
                let mut attributes =
                    attrs([("tags", AttributeValue::Strings(vec!["original".into()]))]);
                histogram.record(-1.0, Some(&attributes), None);
                attributes.insert(
                    "tags".into(),
                    AttributeValue::Strings(vec!["changed".into()]),
                );
                let measurements = fixture
                    .get_metrics()
                    .expect("Metrics fixtures require a normalized measurement reader")
                    .await;
                assert_eq!(measurements.len(), 1);
                assert_eq!(
                    measurements[0].attributes,
                    attrs([("tags", AttributeValue::Strings(vec!["original".into()]))])
                );
                assert_eq!(measurements[0].boundaries, Some(vec![1.0, 10.0]));
                assert_eq!(measurements[0].description.as_deref(), Some("Original"));
                assert_eq!(measurements[0].context, None);
            }
        ),
        case!(
            "links",
            "records initial and late links without changing parents",
            |fixture, _factory| {
                let target = fixture
                    .context()
                    .start_span_sync(SpanOptions::new("target"), okay)
                    .await
                    .unwrap();
                let mut attributes =
                    attrs([("reason", AttributeValue::Strings(vec!["initial".into()]))]);
                let mut options = SpanOptions::new("linked");
                options.links.push(SpanLink {
                    context: target.clone().into(),
                    attributes: attributes.clone(),
                });
                fixture
                    .context()
                    .start_span_sync(options, |span| {
                        attributes.insert(
                            "reason".into(),
                            AttributeValue::Strings(vec!["mutated".into()]),
                        );
                        span.add_link(SpanLink {
                            context: target.into(),
                            attributes: attrs([("reason", string("late"))]),
                        });
                        span.add_link(SpanLink::new(TelemetryHandle::Static(
                            &NOOP_TELEMETRY_CONTEXT as &dyn TelemetryContext,
                        )));
                        okay(())
                    })
                    .await
                    .unwrap();
                let spans = fixture.get_spans().await;
                let linked = find_span(&spans, "linked");
                assert_eq!(linked.parent_id, None);
                assert_eq!(linked.parent_context, None);
                assert_eq!(linked.links.len(), 2);
                assert!(
                    linked
                        .links
                        .iter()
                        .all(|link| link.context == find_span(&spans, "target").context)
                );
                assert_eq!(
                    linked.links[0].attributes,
                    attrs([("reason", AttributeValue::Strings(vec!["initial".into()]))])
                );
                assert_eq!(
                    linked.links[1].attributes,
                    attrs([("reason", string("late"))])
                );
            }
        ),
        case!(
            "links",
            "ignores links added after source settlement",
            |fixture, _factory| {
                let source = fixture
                    .context()
                    .start_span_sync(SpanOptions::new("link-source"), okay)
                    .await
                    .unwrap();
                source.add_link(SpanLink::new(source.clone()));
                assert!(
                    find_span(&fixture.get_spans().await, "link-source")
                        .links
                        .is_empty()
                );
            }
        ),
        case!(
            "propagation",
            "roundtrips parent identity through JSON without retaining the carrier",
            |fixture, _factory| {
                let Some(propagation) = fixture.propagation() else {
                    return;
                };
                fixture
                    .context()
                    .start_span(SpanOptions::new("sender"), |span| async move {
                        let carrier = propagation.inject(&*span).expect("sender carrier");
                        let mut wire = json_roundtrip(&carrier);
                        let parent = propagation.extract(Some(&wire));
                        for value in wire.values_mut() {
                            *value = "mutated".into();
                        }
                        assert_eq!(
                            parent
                                .start_span_sync(SpanOptions::new("receiver"), |_| okay(42))
                                .await,
                            Ok(42)
                        );
                        assert_eq!(propagation.inject(&*span), Some(carrier));
                        okay(())
                    })
                    .await
                    .unwrap();
                let spans = fixture.get_spans().await;
                assert_eq!(
                    find_span(&spans, "receiver").parent_context.as_ref(),
                    Some(&find_span(&spans, "sender").context)
                );
            }
        ),
        case!(
            "propagation",
            "absent and unknown carriers produce recorded roots",
            |fixture, _factory| {
                let Some(propagation) = fixture.propagation() else {
                    return;
                };
                assert_eq!(propagation.inject(&NOOP_TELEMETRY_CONTEXT), None);
                let carriers = [
                    None,
                    Some(TelemetryCarrier::new()),
                    Some(TelemetryCarrier::from([(
                        "unknown".into(),
                        "format".into(),
                    )])),
                ];
                for (index, carrier) in carriers.iter().enumerate() {
                    let context = propagation.extract(carrier.as_ref());
                    assert_eq!(
                        context
                            .start_span_sync(SpanOptions::new(format!("fallback-{index}")), |_| {
                                okay(42)
                            })
                            .await,
                        Ok(42)
                    );
                }
                assert!(
                    fixture
                        .get_spans()
                        .await
                        .iter()
                        .all(|span| span.parent_context.is_none())
                );
            }
        ),
        case!(
            "propagation",
            "propagates across fresh adapters and multiple hops",
            |fixture, factory| {
                let Some(propagation) = fixture.propagation() else {
                    return;
                };
                using_fixture(factory, async |receiver| {
                    using_fixture(factory, async |worker| {
                        let receiver_propagation =
                            receiver.propagation().expect("receiver propagation");
                        let worker_propagation = worker.propagation().expect("worker propagation");
                        let sender_carrier = fixture
                            .context()
                            .start_span_sync(SpanOptions::new("sender"), |span| {
                                okay(propagation.inject(&*span))
                            })
                            .await
                            .unwrap()
                            .unwrap();
                        let receiver_carrier = receiver_propagation
                            .extract(Some(&json_roundtrip(&sender_carrier)))
                            .start_span_sync(SpanOptions::new("receiver"), |span| {
                                okay(receiver_propagation.inject(&*span))
                            })
                            .await
                            .unwrap()
                            .unwrap();
                        worker_propagation
                            .extract(Some(&json_roundtrip(&receiver_carrier)))
                            .start_span_sync(SpanOptions::new("worker"), |_| okay(()))
                            .await
                            .unwrap();
                        assert_eq!(
                            find_span(&receiver.get_spans().await, "receiver")
                                .parent_context
                                .as_ref(),
                            Some(&sender_carrier)
                        );
                        assert_eq!(
                            find_span(&worker.get_spans().await, "worker")
                                .parent_context
                                .as_ref(),
                            Some(&receiver_carrier)
                        );
                    })
                    .await;
                })
                .await;
            }
        ),
        case!(
            "callback lifecycle",
            "admits once synchronously and preserves the result",
            |fixture, _factory| {
                let admitted = Cell::new(false);
                let calls = Cell::new(0);
                let expected = Arc::new(42);
                let result = fixture
                    .context()
                    .start_span_sync(SpanOptions::new("success"), |_| {
                        admitted.set(true);
                        calls.set(calls.get() + 1);
                        okay(Arc::clone(&expected))
                    });
                assert!(admitted.get());
                assert_eq!(calls.get(), 1);
                assert!(Arc::ptr_eq(&result.await.unwrap(), &expected));
                let spans = fixture.get_spans().await;
                let span = find_span(&spans, "success");
                assert!(span.settled);
                assert_eq!(span.status, SpanStatus::Ok);
            }
        ),
        case!(
            "callback lifecycle",
            "preserves synchronous and asynchronous rejection values",
            |fixture, _factory| {
                let sync = Arc::new(SpanError {
                    name: "Error".into(),
                    message: "sync".into(),
                });
                let async_error = Arc::new("async");
                let context = fixture.context();
                let sync_result = context
                    .start_span_sync(SpanOptions::new("sync-error"), |_| {
                        Err::<(), _>(SpanFailure {
                            value: Arc::clone(&sync),
                            error: Some((*sync).clone()),
                        })
                    })
                    .await
                    .unwrap_err();
                assert!(Arc::ptr_eq(&sync_result, &sync));
                let async_value = Arc::clone(&async_error);
                let async_result = context
                    .start_span(SpanOptions::new("async-error"), |_| async move {
                        Err::<(), _>(SpanFailure::new(async_value))
                    })
                    .await
                    .unwrap_err();
                assert!(Arc::ptr_eq(&async_result, &async_error));
                assert_eq!(
                    context
                        .start_span(SpanOptions::new("undefined-error"), |_| ready(
                            Err::<(), _>(SpanFailure::new(None::<()>))
                        ))
                        .await,
                    Err(None)
                );
                let spans = fixture.get_spans().await;
                assert_eq!(
                    find_span(&spans, "sync-error").status,
                    SpanStatus::Error {
                        error: Some((*sync).clone())
                    }
                );
                for name in ["async-error", "undefined-error"] {
                    assert_eq!(
                        find_span(&spans, name).status,
                        SpanStatus::Error { error: None }
                    );
                }
            }
        ),
        case!(
            "status",
            "uses last explicit status without automatic overwrite",
            |fixture, _factory| {
                let context = fixture.context();
                let error = |message: &str| SpanStatus::Error {
                    error: Some(SpanError {
                        name: "Expected".into(),
                        message: message.into(),
                    }),
                };
                context
                    .start_span_sync(SpanOptions::new("last-status"), |span| {
                        span.set_status(error("first"));
                        span.set_status(SpanStatus::Ok);
                        okay(())
                    })
                    .await
                    .unwrap();
                assert_eq!(
                    context
                        .start_span_sync(SpanOptions::new("explicit-before-throw"), |span| {
                            span.set_status(SpanStatus::Ok);
                            Err::<(), _>(SpanFailure::new("after explicit status"))
                        })
                        .await,
                    Err("after explicit status")
                );
                assert_eq!(
                    context
                        .start_span(SpanOptions::new("explicit-before-rejection"), |span| {
                            span.set_status(error("async failure"));
                            ready(Err::<(), _>(SpanFailure::new(
                                "after async explicit status",
                            )))
                        })
                        .await,
                    Err("after async explicit status")
                );
                assert_eq!(
                    context
                        .start_span_sync(SpanOptions::new("expected-failure"), |span| {
                            span.set_status(error("returned failure"));
                            okay(false)
                        })
                        .await,
                    Ok(false)
                );
                let spans = fixture.get_spans().await;
                assert_eq!(find_span(&spans, "last-status").status, SpanStatus::Ok);
                assert_eq!(
                    find_span(&spans, "explicit-before-throw").status,
                    SpanStatus::Ok
                );
                assert_eq!(
                    find_span(&spans, "explicit-before-rejection").status,
                    error("async failure")
                );
                assert_eq!(
                    find_span(&spans, "expected-failure").status,
                    error("returned failure")
                );
            }
        ),
        case!(
            "recording",
            "merges attributes and records ordered events",
            |fixture, _factory| {
                let mut options = SpanOptions::new("recording");
                options.attributes =
                    attrs([("start", string("value")), ("overwrite", string("start"))]);
                fixture
                    .context()
                    .start_span_sync(options, |span| {
                        span.set_attributes(attrs([
                            ("count", AttributeValue::Number(1.0)),
                            ("overwrite", string("middle")),
                        ]));
                        span.set_attributes(attrs([("overwrite", string("end"))]));
                        span.add_event("first", attrs([("index", AttributeValue::Number(1.0))]));
                        span.add_event("second", attrs([("index", AttributeValue::Number(2.0))]));
                        okay(())
                    })
                    .await
                    .unwrap();
                let spans = fixture.get_spans().await;
                let span = find_span(&spans, "recording");
                assert_eq!(
                    span.attributes,
                    attrs([
                        ("start", string("value")),
                        ("overwrite", string("end")),
                        ("count", AttributeValue::Number(1.0))
                    ])
                );
                assert_eq!(
                    span.events
                        .iter()
                        .map(|event| (event.name.as_str(), event.attributes.clone()))
                        .collect::<Vec<_>>(),
                    [
                        ("first", attrs([("index", AttributeValue::Number(1.0))])),
                        ("second", attrs([("index", AttributeValue::Number(2.0))])),
                    ]
                );
            }
        ),
        case!(
            "recording",
            "makes calls after settlement inert",
            |fixture, _factory| {
                let mut options = SpanOptions::new("settled");
                options.attributes = attrs([("value", string("initial"))]);
                let span = fixture
                    .context()
                    .start_span_sync(options, okay)
                    .await
                    .unwrap();
                span.set_attributes(attrs([("value", string("late"))]));
                span.add_event("late", attrs([("value", AttributeValue::Boolean(true))]));
                span.set_status(SpanStatus::Error { error: None });
                let child_admitted = Cell::new(false);
                let child = span.start_span_sync(SpanOptions::new("late-child"), |_| {
                    child_admitted.set(true);
                    okay(7)
                });
                assert!(child_admitted.get());
                assert_eq!(child.await, Ok(7));
                let spans = fixture.get_spans().await;
                assert_eq!(spans.len(), 1);
                assert_eq!(spans[0].attributes, attrs([("value", string("initial"))]));
                assert!(spans[0].events.is_empty());
                assert_eq!(spans[0].status, SpanStatus::Ok);
            }
        ),
        case!(
            "parentage",
            "records nested and concurrent child relationships",
            |fixture, _factory| {
                fixture
                    .context()
                    .start_span(SpanOptions::new("parent"), |parent| async move {
                        let (release, gate) = oneshot::channel();
                        let first = parent.start_span(SpanOptions::new("first-child"), |_| async {
                            gate.await.unwrap();
                            okay(())
                        });
                        let second = parent
                            .start_span_sync(SpanOptions::new("second-child"), |_| okay("done"));
                        let (first, ()) = join!(first, async {
                            assert_eq!(second.await, Ok("done"));
                            release.send(()).unwrap();
                        });
                        first.unwrap();
                        okay(())
                    })
                    .await
                    .unwrap();
                let spans = fixture.get_spans().await;
                let parent = find_span(&spans, "parent");
                let first = find_span(&spans, "first-child");
                let second = find_span(&spans, "second-child");
                assert_eq!(parent.parent_id, None);
                assert_eq!(first.parent_id, Some(parent.id as f64));
                assert_eq!(second.parent_id, Some(parent.id as f64));
                assert!(second.end_sequence.unwrap() < first.end_sequence.unwrap());
                assert!(first.end_sequence.unwrap() < parent.end_sequence.unwrap());
            }
        ),
    ]
}
