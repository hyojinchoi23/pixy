use crate::attributes;

use attributes::attrs;
use pixy_telemetry::render::render_trace;
use pixy_telemetry::{SpanError, SpanStatus, StoredEvent, StoredLink, StoredSpan};
use serde_json::json;

fn span(id: &str) -> StoredSpan {
    StoredSpan {
        id: id.into(),
        trace_id: "trace".into(),
        parent_id: None,
        name: id.into(),
        started_ms: 0.0,
        ended_ms: 10.0,
        attributes: Default::default(),
        events: Vec::new(),
        links: Vec::new(),
        status: SpanStatus::Ok,
    }
}

fn child(id: &str, parent: &str) -> StoredSpan {
    StoredSpan {
        parent_id: Some(parent.into()),
        ..span(id)
    }
}

fn event(name: &str, time_ms: f64) -> StoredEvent {
    StoredEvent {
        name: name.into(),
        time_ms,
        attributes: Default::default(),
    }
}

fn link(trace_id: &str, span_id: &str) -> StoredLink {
    StoredLink {
        trace_id: trace_id.into(),
        span_id: span_id.into(),
        attributes: None,
    }
}

#[test]
fn renders_unordered_trace() {
    let root = StoredSpan {
        started_ms: 1000.0,
        ended_ms: 1020.0,
        attributes: attrs(json!({
            "request": "a b", "attempt": 2, "cached": false, "tags": ["a", "b"],
            "sizes": [1, 2], "flags": [true, false]
        })),
        events: vec![
            StoredEvent {
                attributes: attrs(json!({"phase": "tools"})),
                ..event("checkpoint", 2.0)
            },
            event("tick", 3.5),
        ],
        links: vec![
            StoredLink {
                attributes: Some(attrs(json!({"reason": "steer"}))),
                ..link("remote-trace", "remote")
            },
            link("other-trace", "other"),
        ],
        ..span("root")
    };
    let first = StoredSpan {
        started_ms: 1005.0,
        ended_ms: 1009.5,
        status: SpanStatus::Error {
            error: Some(SpanError {
                name: "Error".into(),
                message: "failed call".into(),
            }),
        },
        ..child("first", "root")
    };
    let nested = StoredSpan {
        started_ms: 1006.0,
        ended_ms: 1007.0,
        ..child("nested", "first")
    };
    let second = StoredSpan {
        started_ms: 1010.0,
        ended_ms: 1012.0,
        status: SpanStatus::Error { error: None },
        ..child("second", "root")
    };
    let spans = [second, nested, first, root];
    let before = spans.clone();
    assert_eq!(render_trace(&spans), [
        r#"root request="a b" attempt=2 cached=false tags=["a","b"] sizes=[1,2] flags=[true,false] (20ms)"#,
        r#"  · checkpoint phase="tools" (+2ms)"#,
        "  · tick (+3.5ms)",
        r#"  → link trace remote-trace span remote reason="steer""#,
        "  → link trace other-trace span other",
        "  first (4.5ms) error Error: failed call",
        "    nested (1ms)",
        "  second (2ms) error",
    ].join("\n"));
    assert_eq!(spans, before);
}

#[test]
fn treats_missing_parents_as_roots_and_sorts_by_start() {
    let spans = [
        StoredSpan {
            started_ms: 20.0,
            ended_ms: 30.0,
            ..child("later", "external")
        },
        StoredSpan {
            started_ms: 25.0,
            ended_ms: 30.0,
            ..child("child", "later")
        },
        StoredSpan {
            started_ms: 10.0,
            ended_ms: 15.0,
            links: vec![link("trace", "later")],
            ..span("earlier")
        },
    ];
    assert_eq!(
        render_trace(&spans),
        "earlier (5ms)\n  → link trace trace span later\nlater (10ms)\n  child (5ms)"
    );
}

#[test]
fn prints_cross_trace_link_cycles_without_following_them() {
    let spans = [
        StoredSpan {
            name: "server".into(),
            trace_id: "server-trace".into(),
            links: vec![link("worker-trace", "worker:1")],
            ..span("server:1")
        },
        StoredSpan {
            name: "worker".into(),
            trace_id: "worker-trace".into(),
            links: vec![link("server-trace", "server:1")],
            ..span("worker:1")
        },
    ];
    assert_eq!(
        render_trace(&spans),
        "server (10ms)\n  → link trace worker-trace span worker:1\nworker (10ms)\n  → link trace server-trace span server:1"
    );
}

#[test]
fn deduplicates_spans_by_global_id() {
    let root = StoredSpan {
        name: "root".into(),
        ..span("server:1")
    };
    let first = StoredSpan {
        name: "child".into(),
        events: vec![event("done", 3.0)],
        ..child("worker:1", "server:1")
    };
    let grandchild = StoredSpan {
        name: "grandchild".into(),
        ..child("worker:2", "worker:1")
    };
    assert_eq!(
        render_trace(&[first.clone(), root.clone(), grandchild, root, first]),
        "root (10ms)\n  child (10ms)\n    · done (+3ms)\n    grandchild (10ms)"
    );
}

#[test]
fn preserves_input_order_at_equal_times() {
    let spans = [
        span("root"),
        child("z", "root"),
        child("a", "root"),
        span("other"),
    ];
    assert_eq!(
        render_trace(&spans),
        "root (10ms)\n  z (10ms)\n  a (10ms)\nother (10ms)"
    );
    assert_eq!(
        spans,
        [
            span("root"),
            child("z", "root"),
            child("a", "root"),
            span("other")
        ]
    );
}

#[test]
fn escapes_string_attribute_values() {
    let root = StoredSpan {
        attributes: attrs(json!({"text": "line one\n\"line two\""})),
        ..span("root")
    };
    assert_eq!(
        render_trace(&[root]),
        r#"root text="line one\n\"line two\"" (10ms)"#
    );
}

#[test]
fn renders_deep_trees_iteratively() {
    let spans: Vec<_> = (0..2000)
        .map(|index| {
            if index == 0 {
                span("0")
            } else {
                child(&index.to_string(), &(index - 1).to_string())
            }
        })
        .collect();
    let rendered = render_trace(&spans);
    assert_eq!(rendered.lines().count(), spans.len());
    assert!(rendered.ends_with(&format!("{}1999 (10ms)", "  ".repeat(1999))));
}

#[test]
fn renders_microsecond_duration_and_event_time() {
    let root = StoredSpan {
        started_ms: 1_793_789_452_816.123,
        ended_ms: 1_793_789_452_816.431,
        events: vec![event("half", 0.15400000002)],
        ..span("root")
    };
    assert_eq!(render_trace(&[root]), "root (0.308ms)\n  · half (+0.154ms)");
}

#[test]
fn renders_empty_input_as_empty_string() {
    assert_eq!(render_trace(&[]), "");
}

#[test]
fn escapes_control_characters_in_trace_text() {
    let hostile = "\u{1b}]0;PWNED\u{07}\u{1b}[2J";
    let root = StoredSpan {
        name: format!("name{hostile}"),
        attributes: attrs(json!({ (format!("key{hostile}")): hostile })),
        events: vec![event(&format!("event{hostile}"), 1.0)],
        links: vec![link(hostile, &format!("span\u{9b}{hostile}"))],
        status: SpanStatus::Error {
            error: Some(SpanError {
                name: format!("error{hostile}"),
                message: format!("message\u{7f}{hostile}"),
            }),
        },
        ..span("root")
    };
    let rendered = render_trace(&[root]);
    assert!(
        rendered
            .lines()
            .all(|line| !line.chars().any(char::is_control))
    );
    for text in [
        r"name\u001b]0;PWNED\u0007\u001b[2J",
        r"→ link trace \u001b]0;PWNED",
        r"span\u009b",
        r"message\u007f",
        r#"key\u001b]0;PWNED\u0007\u001b[2J="\u001b]0;PWNED\u0007\u001b[2J""#,
    ] {
        assert!(rendered.contains(text), "{rendered}");
    }
}
