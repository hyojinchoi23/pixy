use crate::{attributes, callback};

use std::cell::RefCell;
use std::process::Command;
use std::ptr;

use attributes::attrs;
use callback::okay;
use futures::{FutureExt, TryFutureExt, channel::oneshot, executor::block_on, join};
use pixy_identity::{SESSION_MEMORY_SCOPE, SESSION_MEMORY_SPAN, SESSION_MEMORY_TRACE};
use pixy_telemetry::{
    InMemoryTelemetryContext, NOOP_TELEMETRY_CONTEXT, NOOP_TELEMETRY_PROPAGATION,
    RecordedTelemetryLink, RecordedTelemetrySpan, SpanFailure, SpanLink, SpanOptions,
    TelemetryCarrier, TelemetryContext, TelemetryContextExt, TelemetryPropagation,
};
use serde_json::json;

fn caller_carrier(context: &InMemoryTelemetryContext, name: &str) -> TelemetryCarrier {
    block_on(context.start_span_sync(SpanOptions::new(name), |span| {
        okay(context.inject(&*span).unwrap())
    }))
    .unwrap()
}

#[test]
fn continues_a_parent_in_another_process() {
    const CARRIER_ARG: &str = "pixy-carrier=";
    const OUTPUT_PREFIX: &str = "pixy-spans=";
    if let Some(encoded) =
        std::env::args().find_map(|arg| arg.strip_prefix(CARRIER_ARG).map(str::to_owned))
    {
        let telemetry = InMemoryTelemetryContext::new();
        let wire = serde_json::from_str(&encoded).unwrap();
        block_on(
            telemetry
                .extract_json(&wire)
                .start_span_sync(SpanOptions::new("remote"), |_| okay(())),
        )
        .unwrap();
        println!(
            "{OUTPUT_PREFIX}{}",
            serde_json::to_string(&telemetry.get_spans()).unwrap()
        );
        return;
    }

    let telemetry = InMemoryTelemetryContext::new();
    let carrier = caller_carrier(&telemetry, "caller");
    assert_eq!(
        carrier.keys().map(String::as_str).collect::<Vec<_>>(),
        [
            SESSION_MEMORY_SCOPE,
            SESSION_MEMORY_SPAN,
            SESSION_MEMORY_TRACE
        ]
    );
    let input = format!("{CARRIER_ARG}{}", serde_json::to_string(&carrier).unwrap());
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "propagation::continues_a_parent_in_another_process",
            "--nocapture",
            "--",
            &input,
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let encoded = stdout
        .lines()
        .find_map(|line| line.strip_prefix(OUTPUT_PREFIX))
        .expect("child output");
    let recorded: Vec<RecordedTelemetrySpan> = serde_json::from_str(encoded).unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].parent_context.as_ref(), Some(&carrier));
    assert_eq!(recorded[0].parent_id, None);
    assert_ne!(recorded[0].context, carrier);
    assert_eq!(telemetry.get_spans().len(), 1);
}

#[test]
fn isolates_crossed_concurrent_remote_parents_and_links_shared_roots() {
    let caller = InMemoryTelemetryContext::new();
    let provider = InMemoryTelemetryContext::new();
    let (release, gate) = oneshot::channel();
    let activation_handle = &RefCell::new(None);
    let activation = RefCell::new(None);

    block_on(async {
        let first = caller.start_span(SpanOptions::new("first"), |trigger| {
            let parent = provider.extract(caller.inject(&*trigger).as_ref());
            let operation = parent.start_span(SpanOptions::new("first.method"), |getter| {
                let options = SpanOptions {
                    links: vec![SpanLink::new(getter.clone())],
                    ..SpanOptions::new("activation")
                };
                let shared = provider
                    .start_span(options, move |span| {
                        getter.add_link(SpanLink::new(span.clone()));
                        activation_handle.replace(Some(span));
                        async {
                            gate.await.unwrap();
                            okay(())
                        }
                    })
                    .shared();
                activation.replace(Some(shared.clone()));
                shared.map_err(SpanFailure::new)
            });
            operation.map_err(SpanFailure::new)
        });
        let target = activation_handle.take().unwrap();
        let shared = activation.take().unwrap();
        let later = caller.start_span(SpanOptions::new("later"), |trigger| {
            let parent = provider.extract(caller.inject(&*trigger).as_ref());
            let operation = parent.start_span(SpanOptions::new("later.method"), |getter| {
                getter.add_link(SpanLink::new(target));
                release.send(()).unwrap();
                shared.map_err(SpanFailure::new)
            });
            operation.map_err(SpanFailure::new)
        });
        let (first, later) = join!(first, later);
        first.unwrap();
        later.unwrap();
    });
    let spans = provider.get_spans();
    let root = spans.iter().find(|span| span.name == "activation").unwrap();
    let first = spans
        .iter()
        .find(|span| span.name == "first.method")
        .unwrap();
    let later = spans
        .iter()
        .find(|span| span.name == "later.method")
        .unwrap();
    let triggers = caller.get_spans();
    assert_eq!(triggers.len(), 2);
    assert_eq!(spans.len(), 3);
    assert_eq!(root.parent_context, None);
    assert_eq!(first.parent_context.as_ref(), Some(&triggers[0].context));
    assert_eq!(later.parent_context.as_ref(), Some(&triggers[1].context));
    assert_eq!(root.links[0].context, first.context);
    assert_eq!(later.links[0].context, root.context);
}

#[test]
fn detaches_carriers_and_links_for_settled_targets() {
    let telemetry = InMemoryTelemetryContext::new();
    let target = block_on(telemetry.start_span_sync(SpanOptions::new("target"), okay)).unwrap();
    let original = telemetry.inject(&*target).unwrap();
    let mut injected = telemetry.inject(&*target).unwrap();
    injected.insert(SESSION_MEMORY_SPAN.into(), "999".into());
    assert_eq!(telemetry.inject(&*target).as_ref(), Some(&original));
    let tags = attrs(json!({"tags": ["original"]}));
    let options = SpanOptions {
        links: vec![SpanLink {
            context: target.into(),
            attributes: tags.clone(),
        }],
        ..SpanOptions::new("linked")
    };
    block_on(telemetry.start_span_sync(options, |_| okay(()))).unwrap();
    let mut detached = telemetry.get_spans();
    detached[0]
        .context
        .insert(SESSION_MEMORY_SPAN.into(), "123".into());
    detached[1].links[0]
        .context
        .insert(SESSION_MEMORY_SPAN.into(), "456".into());
    detached[1].links[0].attributes = attrs(json!({"tags": ["mutated"]}));
    assert_eq!(
        telemetry.get_spans()[1].links,
        [RecordedTelemetryLink {
            context: original,
            attributes: tags
        }]
    );
}

#[test]
fn links_a_new_root_to_an_extracted_remote_target() {
    let sender = InMemoryTelemetryContext::new();
    let receiver = InMemoryTelemetryContext::new();
    let carrier = caller_carrier(&sender, "trigger");
    let target = receiver.extract_json(&serde_json::to_value(&carrier).unwrap());
    let reason = attrs(json!({"reason": "restart"}));
    let options = SpanOptions {
        links: vec![SpanLink {
            context: target.clone(),
            attributes: reason.clone(),
        }],
        ..SpanOptions::new("background")
    };
    block_on(receiver.start_span_sync(options, |span| {
        span.add_link(SpanLink::new(target));
        okay(())
    }))
    .unwrap();
    let recorded = receiver.get_spans().remove(0);
    assert_eq!(recorded.parent_context, None);
    assert_eq!(
        recorded.links,
        [
            RecordedTelemetryLink {
                context: carrier.clone(),
                attributes: reason
            },
            RecordedTelemetryLink {
                context: carrier,
                attributes: Default::default()
            },
        ]
    );
}

#[test]
fn uses_the_root_for_absent_and_unknown_carriers() {
    let telemetry = InMemoryTelemetryContext::new();
    let root = telemetry.context_handle();
    for carrier in [
        None,
        Some(TelemetryCarrier::new()),
        Some(TelemetryCarrier::from([(
            "unknown".into(),
            "format".into(),
        )])),
    ] {
        assert!(ptr::addr_eq(&*telemetry.extract(carrier.as_ref()), &*root));
    }
    assert_eq!(
        NOOP_TELEMETRY_PROPAGATION.inject(&NOOP_TELEMETRY_CONTEXT),
        None
    );
    assert!(ptr::addr_eq(
        &*NOOP_TELEMETRY_PROPAGATION.extract_json(&json!({"unknown": "format"})),
        &NOOP_TELEMETRY_CONTEXT as &dyn TelemetryContext
    ));
    block_on(
        NOOP_TELEMETRY_CONTEXT.start_span_sync(SpanOptions::new("noop"), |span| {
            span.add_link(SpanLink::new(span.clone()));
            okay(())
        }),
    )
    .unwrap();
}

#[test]
fn treats_recognized_identifiers_as_opaque_strings() {
    let telemetry = InMemoryTelemetryContext::new();
    let carrier = TelemetryCarrier::from([
        (SESSION_MEMORY_SCOPE.into(), "external-recorder".into()),
        (SESSION_MEMORY_SPAN.into(), "external-span".into()),
        (SESSION_MEMORY_TRACE.into(), "external-trace".into()),
    ]);
    let parent = telemetry.extract(Some(&carrier));
    block_on(parent.start_span_sync(SpanOptions::new("receiver"), |_| okay(()))).unwrap();
    assert_eq!(
        telemetry.get_spans()[0].parent_context.as_ref(),
        Some(&carrier)
    );
}
