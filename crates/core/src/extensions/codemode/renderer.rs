use std::sync::LazyLock;

use pixy_agent::types::AgentToolResult;
use pixy_ai::types::InputContent;
use regex::Regex;

use super::tool::{CodemodeNestedCall, CodemodeNestedCallStatus};

pub const CALL_PREVIEW_COUNT: usize = 8;
pub const COLLAPSED_ARGS_CHARS: usize = 80;

static SCRIPT_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    // INFALLIBLE: This is a fixed regular expression, checked by the renderer tests.
    Regex::new(r"^Script (completed|failed)\nWall time [\d.]+ seconds\nOutput:\n$")
        .expect("static pattern")
});

pub trait RenderTheme {
    fn fg(&self, color: &str, text: &str) -> String;
}

pub fn format_duration(ms: Option<f64>) -> String {
    match ms {
        None => String::new(),
        Some(ms) if ms < 1000.0 => format!("{}ms", ms.round()),
        Some(ms) => format!("{:.1}s", ms / 1000.0),
    }
}

pub fn format_cost(cost: f64) -> String {
    if cost >= 0.01 {
        return format!("${cost:.2}");
    }
    if cost <= 0.0 {
        return "$0.0".to_owned();
    }
    let exponential = format!("{cost:.1e}");
    let (mantissa, exponent) = exponential.split_once('e').unwrap_or((&exponential, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    if exponent < -6 {
        return format!("${mantissa}e{exponent}");
    }
    format!("${cost:.*}", (1 - exponent).max(0) as usize)
}

pub fn status_icon(call: &CodemodeNestedCall, theme: &dyn RenderTheme) -> String {
    match call.status {
        CodemodeNestedCallStatus::Running => theme.fg("warning", "…"),
        CodemodeNestedCallStatus::Ok => theme.fg("success", "✓"),
        CodemodeNestedCallStatus::Error => theme.fg("error", "✗"),
        CodemodeNestedCallStatus::Cancelled => theme.fg("muted", "⊘"),
    }
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn head_units(text: &str, max_units: usize) -> &str {
    let mut units = 0;
    for (index, character) in text.char_indices() {
        units += character.len_utf16();
        if units > max_units {
            return &text[..index];
        }
    }
    text
}

pub fn format_call(call: &CodemodeNestedCall, theme: &dyn RenderTheme, expanded: bool) -> String {
    let args = if !expanded && utf16_len(&call.args) > COLLAPSED_ARGS_CHARS {
        format!("{}...", head_units(&call.args, COLLAPSED_ARGS_CHARS - 3))
    } else {
        call.args.clone()
    };
    let duration = format_duration(call.duration_ms);
    let mut line = format!(
        "{} {}",
        status_icon(call, theme),
        theme.fg("toolTitle", &call.name)
    );
    if !args.is_empty() {
        line.push_str(&format!(" {}", theme.fg("muted", &args)));
    }
    if !duration.is_empty() {
        line.push_str(&format!(" {}", theme.fg("dim", &duration)));
    }
    if let Some(cost) = call.cost.filter(|cost| *cost != 0.0) {
        line.push_str(&format!(" {}", theme.fg("dim", &format_cost(cost))));
    }
    if expanded && let Some(error) = &call.error {
        line.push_str(&format!(
            "\n    {}",
            theme.fg(
                "error",
                &error.split('\n').collect::<Vec<_>>().join("\n    ")
            )
        ));
    }
    line
}

pub fn call_lines(
    calls: &[CodemodeNestedCall],
    theme: &dyn RenderTheme,
    expanded: bool,
    expand_hint: &str,
) -> Vec<String> {
    let shown = if expanded || calls.len() <= CALL_PREVIEW_COUNT {
        calls
    } else {
        &calls[calls.len() - CALL_PREVIEW_COUNT..]
    };
    let mut lines: Vec<String> = shown
        .iter()
        .map(|call| format_call(call, theme, expanded))
        .collect();
    if shown.len() < calls.len() {
        lines.insert(
            0,
            format!(
                "{} {}{}",
                theme.fg(
                    "muted",
                    &format!("... ({} earlier calls,", calls.len() - shown.len())
                ),
                expand_hint,
                theme.fg("muted", ")")
            ),
        );
    }
    let priced: Vec<&CodemodeNestedCall> = calls
        .iter()
        .filter(|call| call.cost.is_some_and(|cost| cost != 0.0))
        .collect();
    if priced.len() > 1 {
        let total: f64 = priced.iter().map(|call| call.cost.unwrap_or(0.0)).sum();
        lines.push(theme.fg("muted", &format!("Model calls: {}", format_cost(total))));
    }
    lines
}

fn text_blocks<'a>(content: impl Iterator<Item = &'a InputContent>) -> String {
    content
        .filter_map(|block| match block {
            InputContent::Text(text) => Some(text.text.replace('\r', "")),
            InputContent::Image(_) => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn script_output(result: &AgentToolResult) -> String {
    let content = result.content.as_deref().unwrap_or_default();
    let detail_enabled = |key| {
        result.details.as_ref().and_then(|details| details.get(key))
            == Some(&serde_json::Value::Bool(true))
    };
    let header = if detail_enabled("leanResult") {
        None
    } else {
        let prefix_len = if detail_enabled("surfacedFailures") {
            3
        } else {
            1
        };
        content.iter().take(prefix_len).position(
            |block| matches!(block, InputContent::Text(text) if SCRIPT_HEADER.is_match(&text.text)),
        )
    };
    let body = content
        .iter()
        .enumerate()
        .filter_map(|(index, block)| (Some(index) != header).then_some(block));
    crate::utils::text::trim_js(&text_blocks(body)).to_owned()
}

pub struct ResultRender<'a> {
    pub calls: &'a [CodemodeNestedCall],
    pub expanded: bool,
    pub is_partial: bool,
    pub is_error: bool,
    pub expand_hint: &'a str,
    pub timer_text: Option<&'a str>,
}

pub fn render_result_text(
    result: &AgentToolResult,
    render: &ResultRender<'_>,
    theme: &dyn RenderTheme,
) -> String {
    let mut sections: Vec<String> = Vec::new();
    if !render.calls.is_empty() {
        sections
            .push(call_lines(render.calls, theme, render.expanded, render.expand_hint).join("\n"));
    }
    let output = if render.is_partial {
        String::new()
    } else {
        script_output(result)
    };
    if !output.is_empty() {
        let color = if render.is_error {
            "error"
        } else {
            "toolOutput"
        };
        sections.push(
            output
                .replace('\t', "   ")
                .split('\n')
                .map(|line| theme.fg(color, line))
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    if let Some(timer) = render.timer_text.filter(|text| !text.is_empty()) {
        sections.push(theme.fg("muted", timer));
    }
    sections.join("\n\n")
}
