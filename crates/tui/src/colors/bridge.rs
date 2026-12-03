use super::*;
use serde_json::{Value, json};

fn color_json(color: Color) -> Value {
    match color {
        Color::Indexed(index) => json!({ "kind": "indexed", "index": js::number(index) }),
        Color::Rgb(RgbColor { r, g, b }) => {
            json!({ "kind": "rgb", "r": js::number(r), "g": js::number(g), "b": js::number(b) })
        }
        Color::Oklch(OklchChannels { l, c, h }) => {
            json!({ "kind": "oklch", "l": js::number(l), "c": js::number(c), "h": js::number(h) })
        }
    }
}

fn number_property(value: &Value, name: &str) -> f64 {
    value.get(name).map_or(f64::NAN, js::to_number)
}

fn read_color(value: &Value) -> Result<Option<Color>, String> {
    js::type_error(value, "kind")?;
    Ok(match value.get("kind").and_then(Value::as_str) {
        Some("indexed") => Some(Color::Indexed(number_property(value, "index"))),
        Some("rgb") => Some(Color::Rgb(oklab::bridge::color(value)?)),
        Some("oklch") => Some(Color::Oklch(OklchChannels {
            l: number_property(value, "l"),
            c: number_property(value, "c"),
            h: number_property(value, "h"),
        })),
        _ => None,
    })
}

fn require_color(value: &Value, error: &str) -> Result<Color, String> {
    read_color(value)?.ok_or_else(|| error.into())
}

const DESTRUCTURE: &str =
    "TypeError: Cannot destructure property 'r' of 'undefined' as it is undefined.";

fn mode(mode: &str) -> TerminalColorMode {
    if mode == "truecolor" {
        TerminalColorMode::Truecolor
    } else {
        TerminalColorMode::Ansi256
    }
}

pub fn indexed_color(index: f64) -> Result<Value, String> {
    super::indexed_color(index).map(color_json)
}

pub fn rgb_color(red: Value, green: Value, blue: Value) -> Result<Value, String> {
    let number = |value: &Value| js::as_number(value).unwrap_or(f64::NAN);
    super::rgb_color(number(&red), number(&green), number(&blue)).map(color_json)
}

pub fn oklch_color(l: f64, c: f64, h: f64) -> Result<Value, String> {
    super::oklch_color(l, c, h).map(color_json)
}

pub fn okhsl_color(h: f64, s: f64, l: f64) -> Result<Value, String> {
    super::okhsl_color(h, s, l).map(color_json)
}

pub fn parse_color(value: Value) -> Result<Value, String> {
    if let Some(index) = js::as_number(&value) {
        indexed_color(index)
    } else {
        super::parse_color(&js::to_string(&value)).map(color_json)
    }
}

pub type RgbResponse = Value;

pub fn color_to_rgb(value: Value) -> Result<RgbResponse, String> {
    let color = match read_color(&value)? {
        None => return Ok(js::undefined()),
        Some(Color::Rgb(_)) => {
            return Ok(json!({
                "r": value.get("r").cloned().unwrap_or_else(js::undefined),
                "g": value.get("g").cloned().unwrap_or_else(js::undefined),
                "b": value.get("b").cloned().unwrap_or_else(js::undefined),
            }));
        }
        Some(Color::Indexed(index)) if index < 16.0 && (index < 0.0 || index.fract() != 0.0) => {
            return Ok(json!({}));
        }
        Some(Color::Indexed(index)) if (16.0..232.0).contains(&index) && index.fract() != 0.0 => {
            let color = indexed_to_rgb(index);
            return Ok(
                json!({ "r": js::number(color.r), "g": js::number(color.g), "b": js::undefined() }),
            );
        }
        Some(color) => color,
    };
    Ok(super::color_to_rgb(color).to_json())
}

pub fn color_to_oklch(value: Value) -> Result<Value, String> {
    let color = require_color(&value, DESTRUCTURE)?;
    if matches!(color, Color::Oklch(_)) {
        return Ok(json!({
            "l": value.get("l").cloned().unwrap_or_else(js::undefined),
            "c": value.get("c").cloned().unwrap_or_else(js::undefined),
            "h": value.get("h").cloned().unwrap_or_else(js::undefined),
        }));
    }
    let channels = super::color_to_oklch(color);
    Ok(
        json!({ "l": js::number(channels.l), "c": js::number(channels.c), "h": js::number(channels.h) }),
    )
}

pub fn color_to_okhsl(value: Value) -> Result<Value, String> {
    let color = require_color(&value, DESTRUCTURE)?;
    Ok(oklab::bridge::okhsl_json(super::color_to_okhsl(color)))
}

pub fn color_to_hex(value: Value) -> Result<String, String> {
    let color = require_color(
        &value,
        "TypeError: Cannot destructure property 'r' of 'colorToRgb(...)' as it is undefined.",
    )?;
    Ok(super::color_to_hex(color))
}

pub fn mix_colors(
    first: Value,
    second: Value,
    amount: f64,
    space: Option<&str>,
) -> Result<Value, String> {
    require_mix_amount(amount)?;
    let srgb = space == Some("srgb");
    let error = if srgb {
        "TypeError: Cannot read properties of undefined (reading 'r')"
    } else {
        DESTRUCTURE
    };
    let first = require_color(&first, error)?;
    let second = require_color(&second, error)?;
    let space = if srgb {
        ColorMixSpace::Srgb
    } else {
        ColorMixSpace::Oklch
    };
    super::mix_colors(first, second, amount, space).map(color_json)
}

fn ansi(value: &Value, mode: TerminalColorMode, layer: u8) -> Result<String, String> {
    let color = require_color(
        value,
        "TypeError: Cannot read properties of undefined (reading 'r')",
    )?;
    if matches!(color, Color::Indexed(_)) {
        let index = value
            .get("index")
            .map_or_else(|| "undefined".into(), js::to_string);
        return Ok(format!("\x1b[{layer};5;{index}m"));
    }
    Ok(color_ansi(color, mode, layer))
}

pub fn foreground_ansi(value: Value, mode_value: &str) -> Result<String, String> {
    ansi(&value, mode(mode_value), 38)
}

pub fn background_ansi(value: Value, mode_value: &str) -> Result<String, String> {
    ansi(&value, mode(mode_value), 48)
}

fn attributes(value: &Value) -> Result<TextAttributes, String> {
    js::type_error(value, "bold")?;
    let enabled = |name| value.get(name).is_some_and(js::truthy);
    Ok(TextAttributes {
        bold: value.is_string() || enabled("bold"),
        dim: enabled("dim"),
        italic: enabled("italic"),
        underline: enabled("underline"),
        inverse: enabled("inverse"),
        strikethrough: enabled("strikethrough"),
    })
}

pub fn style_text(text: &str, options: Value, mode_value: &str) -> Result<String, String> {
    js::type_error(&options, "fg")?;
    let mode = mode(mode_value);
    let fg = options
        .get("fg")
        .filter(|value| js::truthy(value))
        .map(|value| ansi(value, mode, 38))
        .transpose()?;
    let bg = options
        .get("bg")
        .filter(|value| js::truthy(value))
        .map(|value| ansi(value, mode, 48))
        .transpose()?;
    Ok(super::style_text_with_ansi(
        text,
        fg.as_deref(),
        bg.as_deref(),
        attributes(&options)?,
    ))
}

pub fn style_text_with_ansi(
    text: &str,
    fg: Option<&str>,
    bg: Option<&str>,
    options: Value,
) -> Result<String, String> {
    Ok(super::style_text_with_ansi(
        text,
        fg,
        bg,
        attributes(&options)?,
    ))
}
