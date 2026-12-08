use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde_json::{Map, Value};

pub(crate) fn stringify_object(data: &Map<String, Value>) -> serde_json::Result<String> {
    let mut output = String::new();
    write_object(&mut output, data, Some(0))?;
    Ok(output)
}

pub(crate) fn stringify_compact(value: &Value) -> serde_json::Result<String> {
    let mut output = String::new();
    write_value(&mut output, value, None)?;
    Ok(output)
}

pub(crate) fn ordered(data: &Map<String, Value>) -> Vec<(&String, &Value)> {
    let mut entries: Vec<_> = data.iter().collect();
    entries.sort_by_key(|(key, _)| {
        if key.len() > 1 && key.starts_with('0') || !key.bytes().all(|byte| byte.is_ascii_digit()) {
            return u32::MAX;
        }
        key.parse::<u32>().unwrap_or(u32::MAX)
    });
    entries
}

fn write_object(
    output: &mut String,
    data: &Map<String, Value>,
    indent: Option<usize>,
) -> serde_json::Result<()> {
    output.push('{');
    let child_indent = indent.map(|level| level + 2);
    for (index, (key, value)) in ordered(data).into_iter().enumerate() {
        write_indent(output, child_indent, index != 0);
        output.push_str(&serde_json::to_string(key)?);
        output.push(':');
        if indent.is_some() {
            output.push(' ');
        }
        write_value(output, value, child_indent)?;
    }
    if !data.is_empty() {
        write_indent(output, indent, false);
    }
    output.push('}');
    Ok(())
}

pub(crate) fn write_value(
    output: &mut String,
    value: &Value,
    indent: Option<usize>,
) -> serde_json::Result<()> {
    match value {
        Value::Object(data) => write_object(output, data, indent)?,
        Value::Array(items) => {
            output.push('[');
            let child_indent = indent.map(|level| level + 2);
            for (index, item) in items.iter().enumerate() {
                write_indent(output, child_indent, index != 0);
                write_value(output, item, child_indent)?;
            }
            if !items.is_empty() {
                write_indent(output, indent, false);
            }
            output.push(']');
        }
        Value::Number(number) => {
            let number = number.as_f64().ok_or_else(|| {
                serde_json::Error::io(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "Invalid JSON number",
                ))
            })?;
            output.push_str(ryu_js::Buffer::new().format(number));
        }
        _ => output.push_str(&serde_json::to_string(value)?),
    }
    Ok(())
}

fn write_indent(output: &mut String, indent: Option<usize>, comma: bool) {
    if comma {
        output.push(',');
    }
    if let Some(indent) = indent {
        output.push('\n');
        output.extend(std::iter::repeat_n(' ', indent));
    }
}

/// Parses JSON the way `JSON.parse` accepts it: unpaired UTF-16 surrogate
/// escapes, which serde_json rejects, are read as U+FFFD instead of failing.
pub(crate) fn parse_js(text: &str) -> serde_json::Result<Value> {
    serde_json::from_str(text).or_else(|error| {
        let repaired = replace_unpaired_surrogates(text);
        if repaired == text {
            Err(error)
        } else {
            serde_json::from_str(&repaired)
        }
    })
}

fn surrogate_at(bytes: &[u8], index: usize) -> Option<u16> {
    let hex = bytes.get(index..index + 6)?;
    if hex[0] != b'\\' || hex[1] != b'u' {
        return None;
    }
    let code = u16::from_str_radix(std::str::from_utf8(&hex[2..]).ok()?, 16).ok()?;
    (0xD800..=0xDFFF).contains(&code).then_some(code)
}

fn replace_unpaired_surrogates(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut output = String::with_capacity(text.len());
    let mut in_string = false;
    let mut index = 0;
    let mut copied = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'"' => {
                in_string = !in_string;
                index += 1;
            }
            b'\\' if in_string => match surrogate_at(bytes, index) {
                Some(0xD800..=0xDBFF)
                    if surrogate_at(bytes, index + 6).is_some_and(|low| low >= 0xDC00) =>
                {
                    index += 12;
                }
                Some(_) => {
                    output.push_str(&text[copied..index]);
                    output.push_str("\\ufffd");
                    index += 6;
                    copied = index;
                }
                None => index += 2,
            },
            _ => index += 1,
        }
    }
    output.push_str(&text[copied..]);
    output
}

pub(crate) fn strip_json_comments(input: &str) -> String {
    static COMMENTS: LazyLock<Regex> = LazyLock::new(|| {
        // INFALLIBLE: This is a fixed regular expression, checked by the model configuration tests.
        Regex::new(concat!(r#""(?:\\.|[^"\\])*"|"#, "/", r"/[^\n]*"))
            .expect("valid JSON token pattern")
    });
    static COMMAS: LazyLock<Regex> = LazyLock::new(|| {
        // INFALLIBLE: This is a fixed regular expression, checked by the model configuration tests.
        Regex::new(r#""(?:\\.|[^"\\])*"|(,)([\s]*[}\]])"#).expect("valid JSON comma pattern")
    });
    let without_comments = COMMENTS.replace_all(input, |capture: &Captures<'_>| {
        if capture[0].starts_with('"') {
            capture[0].to_owned()
        } else {
            String::new()
        }
    });
    COMMAS
        .replace_all(&without_comments, |capture: &Captures<'_>| {
            capture
                .get(2)
                .map_or(&capture[0], |tail| tail.as_str())
                .to_owned()
        })
        .into_owned()
}
