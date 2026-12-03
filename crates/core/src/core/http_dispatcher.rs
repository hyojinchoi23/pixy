use serde_json::Value;

use crate::utils::text::trim_js;

pub const DEFAULT_HTTP_IDLE_TIMEOUT_MS: u64 = 300_000;

fn parse_number(text: &str) -> Option<f64> {
    let text = trim_js(text);
    if text.is_empty() {
        return None;
    }
    let radix = match text.as_bytes().get(..2) {
        Some([b'0', b'x' | b'X']) => 16,
        Some([b'0', b'b' | b'B']) => 2,
        Some([b'0', b'o' | b'O']) => 8,
        _ => return text.parse().ok(),
    };
    let digits = text.get(2..).filter(|digits| !digits.is_empty())?;
    digits.chars().try_fold(0.0, |value, digit| {
        digit
            .to_digit(radix)
            .map(|digit| value * f64::from(radix) + f64::from(digit))
    })
}

pub fn parse_http_idle_timeout_ms(value: &Value) -> Option<f64> {
    let value = match value {
        Value::String(text) if trim_js(text).eq_ignore_ascii_case("disabled") => return Some(0.0),
        Value::String(text) => parse_number(text)?,
        _ => value.as_f64()?,
    };
    (value.is_finite() && value >= 0.0).then(|| value.floor())
}
