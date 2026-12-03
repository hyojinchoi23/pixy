use serde_json::{Value, json};

use super::streaming_json::StreamingJsonParser;

pub fn repair_json(json: &str) -> String {
    let mut repaired = String::with_capacity(json.len());
    let mut in_string = false;
    let mut chars = json.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '"' {
            in_string = !in_string;
            repaired.push(ch);
        } else if !in_string {
            repaired.push(ch);
        } else if ch == '\\' {
            let mut next = chars.clone();
            match next.next() {
                Some(ch @ ('"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't')) => {
                    repaired.push('\\');
                    repaired.push(ch);
                    chars.next();
                }
                Some('u')
                    if (0..4)
                        .all(|_| next.next().is_some_and(|digit| digit.is_ascii_hexdigit())) =>
                {
                    repaired.push('\\');
                    for unit in chars.by_ref().take(5) {
                        repaired.push(unit);
                    }
                }
                _ => repaired.push_str("\\\\"),
            }
        } else {
            match ch {
                '\u{0008}' => repaired.push_str("\\b"),
                '\u{000c}' => repaired.push_str("\\f"),
                '\n' => repaired.push_str("\\n"),
                '\r' => repaired.push_str("\\r"),
                '\t' => repaired.push_str("\\t"),
                ch if ch <= '\u{001f}' => repaired.push_str(&format!("\\u{:04x}", u32::from(ch))),
                ch => repaired.push(ch),
            }
        }
    }
    repaired
}

pub fn parse_json_with_repair(json: &str) -> Result<Value, serde_json::Error> {
    serde_json::from_str(json).or_else(|error| {
        let repaired = repair_json(json);
        if repaired == json {
            Err(error)
        } else {
            serde_json::from_str(&repaired)
        }
    })
}

pub fn parse_streaming_json(text: &str) -> Value {
    match parse_json_with_repair(text) {
        Ok(value) => value,
        Err(_) => {
            let mut parser = StreamingJsonParser::default();
            parser.append(text);
            parser
                .snapshot_value()
                .filter(|value| !value.is_null())
                .unwrap_or_else(|| json!({}))
        }
    }
}

pub fn parse_tool_call_arguments(text: &str) -> (Value, Option<String>) {
    if text.trim().is_empty() {
        return (json!({}), None);
    }

    let parsed = serde_json::from_str::<Value>(text);
    let parsed = match parsed {
        Ok(value) => Ok(value),
        Err(error) => {
            let repaired = repair_json(text);
            if repaired == text {
                Err(json_error(text, &error))
            } else {
                serde_json::from_str(&repaired).map_err(|error| json_error(&repaired, &error))
            }
        }
    };

    match parsed {
        Ok(value) if value.is_object() => (value, None),
        Ok(_) => invalid_arguments("Tool arguments must be a JSON object", text),
        Err(error) => invalid_arguments(&error, text),
    }
}

fn invalid_arguments(error: &str, text: &str) -> (Value, Option<String>) {
    (
        json!({}),
        Some(format!("{error}\n\nReceived arguments:\n{text}")),
    )
}

pub(crate) fn format_json_error(text: &str, error: &serde_json::Error) -> String {
    json_error(&repair_json(text), error)
}

fn json_error(text: &str, error: &serde_json::Error) -> String {
    let line = error.line();
    let column = error.column();
    let mut lines = text.split_inclusive('\n');
    let line_start: usize = lines
        .by_ref()
        .take(line.saturating_sub(1))
        .map(str::len)
        .sum();
    let line_text = lines.next().unwrap_or_default();
    let mut local = column.min(line_text.len());
    if !error.is_eof() {
        local = local.saturating_sub(1);
    }
    while !line_text.is_char_boundary(local) {
        local -= 1;
    }
    let position = text[..line_start + local].encode_utf16().count();
    let column = line_text[..local].encode_utf16().count() + 1;
    let description = error.to_string();
    let previous = text[..line_start + local].trim_end().chars().next_back();
    let message = if description.starts_with("key must be a string") {
        if previous == Some(',') {
            "Expected double-quoted property name in JSON"
        } else {
            "Expected property name or '}' in JSON"
        }
    } else if description.starts_with("expected `:`") {
        "Expected ':' after property name in JSON"
    } else if description.starts_with("expected `,` or `}`") {
        "Expected ',' or '}' after property value in JSON"
    } else if description.starts_with("expected `,` or `]`") {
        "Expected ',' or ']' after array element in JSON"
    } else if description.starts_with("trailing characters") {
        "Unexpected non-whitespace character after JSON"
    } else if description.starts_with("EOF while parsing a string") {
        "Unterminated string in JSON"
    } else if description.starts_with("EOF while parsing an object") {
        match previous {
            Some('{') => "Expected property name or '}' in JSON",
            Some(',') => "Expected double-quoted property name in JSON",
            Some('"') => "Expected ':' after property name in JSON",
            _ => "Expected ',' or '}' after property value in JSON",
        }
    } else if description.starts_with("EOF while parsing a list")
        && !matches!(previous, Some('[' | ','))
    {
        "Expected ',' or ']' after array element in JSON"
    } else if error.is_eof() {
        return "Unexpected end of JSON input".into();
    } else if description.starts_with("invalid number") {
        return format!(
            "Unexpected number in JSON at position {position} (line {line} column {column})"
        );
    } else {
        let token = text[line_start + local..]
            .chars()
            .next()
            .unwrap_or_default();
        if matches!(text, "undefined" | "NaN" | "Infinity" | "[object Object]") {
            return format!("\"{text}\" is not valid JSON");
        }
        let excerpt = if text.encode_utf16().count() <= 20 {
            format!("\"{text}\"")
        } else {
            let prefix: String = text.chars().take(10).collect();
            format!("\"{prefix}\"...")
        };
        return format!("Unexpected token '{token}', {excerpt} is not valid JSON");
    };
    format!("{message} at position {position} (line {line} column {column})")
}
