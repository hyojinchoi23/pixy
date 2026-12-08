use std::{fmt::Display, sync::Arc};

use pixy_agent::types::AgentMessage;
use pixy_ai::types::{AssistantContent, AssistantMessage, Content, Message, UserMessage};
use serde_json::{Value, json};

use crate::core::settings_schema::Settings;

pub(super) const METER_ROLE: &str = "meter";

pub(super) fn prepare_meter(
    messages: &[AgentMessage],
    settings: &Settings,
    context_window: i64,
) -> Option<AgentMessage> {
    let mode = settings
        .get("experimental")
        .and_then(|value| value.pointer("/meter"))
        .and_then(Value::as_str)?;
    if !matches!(mode, "log" | "mark") {
        return None;
    }
    let first_timestamp = messages.first().and_then(timestamp);
    let mut meter = Meter::default();
    let mut tool_turn = false;
    let mut has_result = false;
    for message in messages {
        match message {
            AgentMessage::Llm(Message::Assistant(assistant)) => {
                tool_turn = meter.record_assistant(assistant);
                has_result = false;
            }
            AgentMessage::Partial(assistant) => {
                tool_turn = assistant.read(|assistant| meter.record_assistant(assistant));
                has_result = false;
            }
            AgentMessage::Llm(Message::ToolResult(_)) => has_result = true,
            AgentMessage::Custom(value) if value["role"] == METER_ROLE => tool_turn = false,
            _ => {}
        }
    }
    if tool_turn && has_result {
        meter.message(first_timestamp, context_window, mode == "mark")
    } else {
        None
    }
}

pub(super) fn replay_meter(message: AgentMessage) -> AgentMessage {
    if let AgentMessage::Custom(value) = &message
        && value["role"] == METER_ROLE
        && let (Some(text), Some(timestamp)) =
            (value["content"].as_str(), value["timestamp"].as_i64())
    {
        return Message::User(Arc::new(UserMessage {
            content: Content::Text(text.to_owned()),
            timestamp,
            host_context: false,
        }))
        .into();
    }
    message
}

fn timestamp(message: &AgentMessage) -> Option<i64> {
    match message {
        AgentMessage::Llm(Message::System(message)) => Some(message.timestamp),
        AgentMessage::Llm(Message::User(message) | Message::Developer(message)) => {
            Some(message.timestamp)
        }
        AgentMessage::Llm(Message::Assistant(message)) => Some(message.timestamp),
        AgentMessage::Llm(Message::ToolResult(message)) => Some(message.timestamp),
        AgentMessage::Partial(message) => Some(message.read(|assistant| assistant.timestamp)),
        AgentMessage::Custom(value) => value.get("timestamp").and_then(Value::as_i64),
    }
}

#[derive(Default)]
struct Meter {
    turn: usize,
    timestamp: Option<i64>,
    context: i128,
    input: i128,
    cached: i128,
    output: i128,
    cost: f64,
}

impl Meter {
    fn record_assistant(&mut self, assistant: &AssistantMessage) -> bool {
        let usage = &assistant.usage;
        let cached = i128::from(usage.cache_read);
        let input = i128::from(usage.input) + cached + i128::from(usage.cache_write);
        let output = i128::from(usage.output);
        self.turn += 1;
        self.timestamp = Some(assistant.timestamp);
        self.context = input + output;
        self.input += input;
        self.cached += cached;
        self.output += output;
        self.cost += usage.cost.total;
        assistant
            .content
            .iter()
            .any(|block| matches!(block, AssistantContent::ToolCall(_)))
    }

    fn message(
        &self,
        first_timestamp: Option<i64>,
        context_window: i64,
        turn_only: bool,
    ) -> Option<AgentMessage> {
        let timestamp = self.timestamp?;
        if turn_only {
            return Some(meter_record(
                format!("[meter] turn {}", grouped(self.turn)),
                timestamp,
            ));
        }
        let elapsed_ms = i128::from(timestamp) - i128::from(first_timestamp.unwrap_or(timestamp));
        let elapsed = grouped(format_args!("{:.1}", elapsed_ms as f64 / 60_000.0));
        let window = if context_window > 0 {
            format!(" / {}", grouped(context_window))
        } else {
            String::new()
        };
        let cost = if self.cost != 0.0 {
            format!(" | ${}", grouped(format_args!("{:.4}", self.cost)))
        } else {
            String::new()
        };
        let text = format!(
            "[meter] turn {} | context {}{window} tokens | total in {} (cached {}) out {}{cost} | {elapsed} min elapsed",
            grouped(self.turn),
            grouped(self.context),
            grouped(self.input),
            grouped(self.cached),
            grouped(self.output),
        );
        Some(meter_record(text, timestamp))
    }
}

fn meter_record(text: String, timestamp: i64) -> AgentMessage {
    AgentMessage::Custom(Arc::new(json!({
        "role": METER_ROLE,
        "content": text,
        "timestamp": timestamp,
    })))
}

fn grouped(number: impl Display) -> String {
    let formatted = number.to_string();
    let whole_start = usize::from(formatted.starts_with('-'));
    let whole_end = formatted.find('.').unwrap_or(formatted.len());
    let mut grouped = String::with_capacity(formatted.len());
    for (index, digit) in formatted.char_indices() {
        if index > whole_start && index < whole_end && (whole_end - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

#[cfg(test)]
mod tests {
    use pixy_ai::types::Usage;
    use serde_json::{Value, json};

    use super::*;

    fn settings(mode: Value) -> Settings {
        json!({ "experimental": { "meter": mode } })
            .as_object()
            .unwrap()
            .clone()
    }

    fn message(value: Value) -> AgentMessage {
        serde_json::from_value(value).unwrap()
    }

    fn assistant(timestamp: i64, usage: Usage, tool_ids: &[&str]) -> AgentMessage {
        let content = if tool_ids.is_empty() {
            vec![json!({ "type": "text", "text": "answer" })]
        } else {
            tool_ids
                .iter()
                .map(|id| json!({ "type": "toolCall", "id": id, "name": "read", "arguments": {} }))
                .collect()
        };
        message(json!({
            "role": "assistant",
            "content": content,
            "api": "openai-responses",
            "provider": "openai",
            "model": "test",
            "usage": usage,
            "stopReason": if tool_ids.is_empty() { "stop" } else { "toolUse" },
            "timestamp": timestamp,
        }))
    }

    fn tool_result(id: &str, timestamp: i64) -> AgentMessage {
        message(json!({
            "role": "toolResult",
            "toolCallId": id,
            "toolName": "read",
            "content": [{"type": "text", "text": "result"}],
            "isError": false,
            "timestamp": timestamp,
        }))
    }

    fn history() -> Vec<AgentMessage> {
        let mut usage = Usage {
            input: 12_345,
            cache_read: 1_234,
            cache_write: 2_000,
            output: 1_002,
            ..Usage::default()
        };
        usage.cost.total = 0.123456;
        vec![
            message(json!({ "role": "user", "content": "request", "timestamp": 1_000 })),
            assistant(91_000, usage, &["a", "b"]),
            tool_result("a", 92_000),
            tool_result("b", 93_000),
        ]
    }

    fn meter_text(message: &AgentMessage) -> String {
        let value = serde_json::to_value(replay_meter(message.clone())).unwrap();
        assert_eq!(value["role"], "user");
        value["content"].as_str().unwrap().to_owned()
    }

    const FIRST_LINE: &str = "[meter] turn 1 | context 16,581 / 128,000 tokens | total in 15,579 (cached 1,234) out 1,002 | $0.1235 | 1.5 min elapsed";

    #[test]
    fn meter_off_creates_no_record() {
        let history = history();
        for config in [
            Settings::new(),
            settings(json!("other")),
            settings(json!(true)),
        ] {
            assert!(prepare_meter(&history, &config, 128_000).is_none());
        }
    }

    #[test]
    fn meter_log_records_one_line_per_tool_turn() {
        let mut history = history();
        let settings = settings(json!("log"));
        let first = prepare_meter(&history, &settings, 128_000).unwrap();
        assert_eq!(meter_text(&first), FIRST_LINE);
        history.push(first);
        assert!(prepare_meter(&history, &settings, 128_000).is_none());

        history.extend([
            assistant(
                121_000,
                Usage {
                    input: 3,
                    output: 5,
                    ..Usage::default()
                },
                &["c"],
            ),
            tool_result("c", 122_000),
        ]);
        let second = prepare_meter(&history, &settings, 128_000).unwrap();
        assert_eq!(
            meter_text(&second),
            "[meter] turn 2 | context 8 / 128,000 tokens | total in 15,582 (cached 1,234) out 1,007 | $0.1235 | 2.0 min elapsed"
        );
        history.push(assistant(131_000, Usage::default(), &[]));
        assert!(prepare_meter(&history, &settings, 128_000).is_none());
    }

    #[test]
    fn meter_mark_records_only_the_turn() {
        let mark = prepare_meter(&history(), &settings(json!("mark")), 128_000).unwrap();
        assert_eq!(meter_text(&mark), "[meter] turn 1");
    }

    #[test]
    fn meter_format_omits_unknown_window_and_zero_cost() {
        let mut history = history();
        history[1] = assistant(
            31_000,
            Usage {
                cache_read: 10_000,
                output: 1_234,
                ..Usage::default()
            },
            &["a", "b"],
        );
        let log = prepare_meter(&history, &settings(json!("log")), 0).unwrap();
        assert_eq!(
            meter_text(&log),
            "[meter] turn 1 | context 11,234 tokens | total in 10,000 (cached 10,000) out 1,234 | 0.5 min elapsed"
        );
    }
}
