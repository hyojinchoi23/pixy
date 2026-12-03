pub(crate) fn whitespace(ch: char) -> bool {
    matches!(
        ch,
        '\u{9}'..='\u{d}' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}'
        | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

use serde_json::{Value, json};

pub(crate) fn number(value: f64) -> Value {
    if !value.is_finite() || value == 0.0 && value.is_sign_negative() {
        let marker = if value == 0.0 {
            "-0"
        } else if value.is_nan() {
            "NaN"
        } else if value.is_sign_positive() {
            "Infinity"
        } else {
            "-Infinity"
        };
        json!({ "$num": marker })
    } else {
        Value::from(value)
    }
}

pub(crate) fn as_number(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| {
        match value
            .as_object()
            .filter(|obj| obj.len() == 1)?
            .get("$num")?
            .as_str()?
        {
            "-0" => Some(-0.0),
            "NaN" => Some(f64::NAN),
            "Infinity" => Some(f64::INFINITY),
            "-Infinity" => Some(f64::NEG_INFINITY),
            _ => None,
        }
    })
}

pub(crate) fn number_string(value: f64) -> String {
    ryu_js::Buffer::new().format(value).into()
}

pub(crate) fn undefined() -> Value {
    json!({ "$undefined": true })
}

pub(crate) fn is_undefined(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|obj| obj.len() == 1 && obj.get("$undefined") == Some(&Value::Bool(true)))
}

pub(crate) fn type_error(value: &Value, property: &str) -> Result<(), String> {
    let name = if value.is_null() {
        "null"
    } else if is_undefined(value) {
        "undefined"
    } else {
        return Ok(());
    };
    Err(format!(
        "TypeError: Cannot read properties of {name} (reading '{property}')"
    ))
}

pub(crate) fn to_string(value: &Value) -> String {
    if let Some(value) = as_number(value) {
        return number_string(value);
    }
    if is_undefined(value) {
        return "undefined".into();
    }
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "null".into(),
        Value::Bool(value) => value.to_string(),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                if item.is_null() || is_undefined(item) {
                    String::new()
                } else {
                    to_string(item)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        _ => "[object Object]".into(),
    }
}

pub(crate) fn to_number(value: &Value) -> f64 {
    if let Some(n) = as_number(value) {
        return n;
    }
    match value {
        Value::Null => 0.0,
        Value::Bool(value) => f64::from(*value),
        Value::String(_) | Value::Array(_) => parse_number(&to_string(value)),
        _ => f64::NAN,
    }
}

fn parse_number(text: &str) -> f64 {
    let text = text.trim_matches(whitespace);
    match text {
        "" => 0.0,
        "Infinity" | "+Infinity" => f64::INFINITY,
        "-Infinity" => f64::NEG_INFINITY,
        _ => {
            if let Some(prefix) = text.get(..2) {
                match prefix {
                    "0x" | "0X" => return parse_radix(&text[2..], 16),
                    "0o" | "0O" => return parse_radix(&text[2..], 8),
                    "0b" | "0B" => return parse_radix(&text[2..], 2),
                    _ => {}
                }
            }
            if text.contains(['i', 'I']) {
                f64::NAN
            } else {
                text.parse().unwrap_or(f64::NAN)
            }
        }
    }
}

pub(crate) fn parse_radix(text: &str, radix: u32) -> f64 {
    if text.is_empty() {
        return f64::NAN;
    }
    if let Ok(value) = u64::from_str_radix(text, radix) {
        return value as f64;
    }
    let bits_per_digit = radix.ilog2();
    let mut significand = 0_u64;
    let mut bits = 0_u32;
    let mut round = false;
    let mut sticky = false;
    for ch in text.chars() {
        let Some(digit) = ch.to_digit(radix) else {
            return f64::NAN;
        };
        for shift in (0..bits_per_digit).rev() {
            let bit = (digit >> shift) & 1;
            if bits == 0 && bit == 0 {
                continue;
            }
            bits += 1;
            match bits {
                1..=53 => significand = (significand << 1) | u64::from(bit),
                54 => round = bit == 1,
                _ => sticky |= bit == 1,
            }
        }
    }
    if round && (sticky || significand % 2 == 1) {
        significand += 1;
    }
    if bits > 1024 {
        f64::INFINITY
    } else {
        (significand as f64) * 2.0_f64.powi(bits.saturating_sub(53) as i32)
    }
}

pub(crate) fn truthy(value: &Value) -> bool {
    if let Some(n) = as_number(value) {
        return n != 0.0 && !n.is_nan();
    }
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::String(text) => !text.is_empty(),
        _ => !is_undefined(value),
    }
}

pub(crate) fn round(value: f64) -> f64 {
    let whole = value.floor();
    if (-0.5..0.0).contains(&value) {
        -0.0
    } else if value - whole >= 0.5 {
        whole + 1.0
    } else {
        whole
    }
}

pub(crate) fn mantissa_hypot(a: f64, b: f64) -> f64 {
    if a.is_infinite() || b.is_infinite() {
        return f64::INFINITY;
    }
    if a.is_nan() || b.is_nan() {
        return f64::NAN;
    }
    let maximum = a.abs().max(b.abs());
    if maximum == 0.0 {
        return 0.0;
    }
    let a = a / maximum;
    let b = b / maximum;
    (a * a + b * b).sqrt() * maximum
}

macro_rules! regex {
    ($pattern:expr, $flags:literal) => {{
        static REGEX: std::sync::LazyLock<::regress::Regex> = std::sync::LazyLock::new(|| {
            // INFALLIBLE: The fixed ECMAScript pattern is compiled by regress.
            ::regress::Regex::with_flags($pattern, $flags).expect("valid ECMAScript regex")
        });
        &*REGEX
    }};
}
pub(crate) use regex;

/// Node 24's V8 cube root, based on FreeBSD msun (Sun Microsystems, 1993).
/// Permission to use, copy, modify, and distribute is granted if this notice is preserved.
pub(crate) fn cbrt(value: f64) -> f64 {
    if !value.is_finite() || value == 0.0 {
        return value;
    }
    let sign = (value.to_bits() >> 32) as u32 & 0x8000_0000;
    let (scaled, bias) = if value.is_subnormal() {
        (value * 18_014_398_509_481_984.0, 0x297f_7893)
    } else {
        (value, 0x2a9f_7893)
    };
    let high = (scaled.to_bits() >> 32) as u32 & 0x7fff_ffff;
    let estimate = f64::from_bits(u64::from(sign | (high / 3 + bias)) << 32);
    let ratio = estimate * estimate * (estimate / value);
    let c = [
        f64::from_bits(0x3ffe_03e6_0f61_e692),
        f64::from_bits(0x3ff9_f160_4a49_d6c2),
        f64::from_bits(0xbffe_28e0_92f0_2420),
        f64::from_bits(0xbfe8_44cb_bee7_51d9),
        f64::from_bits(0x3fc2_b000_d4e4_edd7),
    ];
    let polynomial = ratio.mul_add(ratio.mul_add(c[1], c[2]), c[0]);
    let refined =
        (ratio * (ratio * ratio)).mul_add(ratio.mul_add(c[4], c[3]), polynomial) * estimate;
    let estimate = f64::from_bits((refined.to_bits() & 0xffff_ffff_c000_0000) + 0x8000_0000);
    let ratio = value / (estimate * estimate);
    estimate.mul_add((ratio - estimate) / (estimate + estimate + ratio), estimate)
}

pub(crate) fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

pub(crate) fn utf16_to_byte(text: &str, index: usize) -> usize {
    let mut units = 0;
    for (byte, ch) in text.char_indices() {
        if units + ch.len_utf16() > index {
            return byte;
        }
        units += ch.len_utf16();
    }
    text.len()
}

pub(crate) fn utf16_slice(text: &str, start: usize, end: usize) -> &str {
    let start = utf16_to_byte(text, start);
    let end = utf16_to_byte(text, end).max(start);
    &text[start..end]
}

pub(crate) fn locale_compare(a: &str, b: &str) -> std::cmp::Ordering {
    static COLLATOR: std::sync::LazyLock<icu_collator::CollatorBorrowed<'static>> =
        std::sync::LazyLock::new(|| {
            // INFALLIBLE: The compiled root collation data is always present.
            icu_collator::Collator::try_new(Default::default(), Default::default())
                .expect("root collator")
        });
    COLLATOR.compare(a, b)
}
