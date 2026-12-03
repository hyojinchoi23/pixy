use std::cmp::Ordering;
use std::collections::HashMap;
use std::fmt::Write;

use indexmap::IndexMap;

use crate::memory::microseconds;
use crate::{AttributeValue, SpanAttributes, SpanStatus, StoredSpan};

fn escaped(text: &str) -> String {
    let mut output = String::new();
    for character in text.chars() {
        match character {
            '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}' => {
                let _ = write!(output, "\\u{:04x}", u32::from(character));
            }
            _ => output.push(character),
        }
    }
    output
}

fn js_number(value: f64) -> String {
    if value == 0.0 {
        return "0".to_owned();
    }
    if value.is_infinite() {
        return if value.is_sign_negative() {
            "-Infinity"
        } else {
            "Infinity"
        }
        .to_owned();
    }
    let magnitude = value.abs();
    if value.is_finite() && !(1e-6..1e21).contains(&magnitude) {
        let scientific = format!("{value:e}");
        if let Some((coefficient, exponent)) = scientific.split_once('e')
            && !exponent.starts_with('-')
        {
            return format!("{coefficient}e+{exponent}");
        }
        return scientific;
    }
    value.to_string()
}

fn json_number(value: f64) -> String {
    if value.is_finite() {
        js_number(value)
    } else {
        "null".to_owned()
    }
}

fn json_array(values: impl Iterator<Item = String>) -> String {
    format!("[{}]", values.collect::<Vec<_>>().join(","))
}

fn format_value(value: &AttributeValue) -> String {
    match value {
        AttributeValue::String(value) => serde_json::Value::String(value.clone()).to_string(),
        AttributeValue::Number(value) => json_number(*value),
        AttributeValue::Boolean(value) => value.to_string(),
        AttributeValue::Strings(values) => json_array(
            values
                .iter()
                .map(|value| serde_json::Value::String(value.clone()).to_string()),
        ),
        AttributeValue::Numbers(values) => json_array(values.iter().copied().map(json_number)),
        AttributeValue::Booleans(values) => json_array(values.iter().map(bool::to_string)),
    }
}

fn property_index(key: &str) -> Option<u32> {
    let index = key.parse::<u32>().ok()?;
    (index < u32::MAX && index.to_string() == key).then_some(index)
}

fn format_attributes(attributes: Option<&SpanAttributes>) -> String {
    let Some(attributes) = attributes else {
        return String::new();
    };
    let mut entries: Vec<_> = attributes.iter().collect();
    entries.sort_by_key(|(key, _)| property_index(key).unwrap_or(u32::MAX));
    let mut output = String::new();
    for (key, value) in entries {
        let _ = write!(output, " {}={}", escaped(key), format_value(value));
    }
    output
}

/// Renders stored spans as a chronological forest, treating absent parents as roots.
pub fn render_trace(spans: &[StoredSpan]) -> String {
    let by_id: IndexMap<_, _> = spans.iter().map(|span| (span.id.as_str(), span)).collect();
    let mut ordered: Vec<_> = by_id.values().copied().collect();
    ordered.sort_by(|a, b| {
        a.started_ms
            .partial_cmp(&b.started_ms)
            .unwrap_or(Ordering::Equal)
    });

    let mut roots = Vec::new();
    let mut children: HashMap<&str, Vec<&StoredSpan>> = HashMap::new();
    for span in ordered {
        match span.parent_id.as_deref() {
            Some(parent) if by_id.contains_key(parent) => {
                children.entry(parent).or_default().push(span)
            }
            _ => roots.push(span),
        }
    }

    let mut lines = Vec::new();
    let mut pending: Vec<_> = roots.into_iter().rev().map(|span| (span, 0)).collect();
    while let Some((span, depth)) = pending.pop() {
        let indent = "  ".repeat(depth);
        let error = match &span.status {
            SpanStatus::Ok => String::new(),
            SpanStatus::Error { error: None } => " error".to_owned(),
            SpanStatus::Error { error: Some(error) } => format!(
                " error {}: {}",
                escaped(&error.name),
                escaped(&error.message)
            ),
        };
        lines.push(format!(
            "{indent}{}{} ({}ms){error}",
            escaped(&span.name),
            format_attributes(Some(&span.attributes)),
            js_number(microseconds(span.ended_ms - span.started_ms)),
        ));
        for event in &span.events {
            lines.push(format!(
                "{indent}  · {}{} (+{}ms)",
                escaped(&event.name),
                format_attributes(Some(&event.attributes)),
                js_number(microseconds(event.time_ms)),
            ));
        }
        for link in &span.links {
            lines.push(format!(
                "{indent}  → link trace {} span {}{}",
                escaped(&link.trace_id),
                escaped(&link.span_id),
                format_attributes(link.attributes.as_ref()),
            ));
        }
        if let Some(descendants) = children.get(span.id.as_str()) {
            pending.extend(descendants.iter().rev().map(|span| (*span, depth + 1)));
        }
    }
    lines.join("\n")
}
