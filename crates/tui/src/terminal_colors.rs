use serde_json::{Value, json};

use crate::js;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RgbColor {
    pub r: f64,
    pub g: f64,
    pub b: f64,
}

impl RgbColor {
    pub const fn from_channels([r, g, b]: [f64; 3]) -> Self {
        Self { r, g, b }
    }

    pub const fn channels(self) -> [f64; 3] {
        [self.r, self.g, self.b]
    }

    pub(crate) fn to_json(self) -> Value {
        json!({ "r": js::number(self.r), "g": js::number(self.g), "b": js::number(self.b) })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalColorScheme {
    Dark,
    Light,
}

/// Colors the terminal reports for its current theme.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TerminalColors {
    pub foreground: Option<RgbColor>,
    pub background: Option<RgbColor>,
    pub palette: Option<[RgbColor; 16]>,
}

/// Default foreground (OSC 10), background (OSC 11), or a palette index (OSC 4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OscColorTarget {
    Foreground,
    Background,
    Index(u16),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OscColorResponse {
    pub target: OscColorTarget,
    pub rgb: Option<RgbColor>,
}

fn parse_osc_hex_channel(channel: &str) -> Option<f64> {
    if channel.is_empty() || !channel.bytes().all(|ch| ch.is_ascii_hexdigit()) {
        return None;
    }
    let max = 16.0_f64.powf(channel.len() as f64) - 1.0;
    Some(js::round(js::parse_radix(channel, 16) / max * 255.0))
}

fn parse_osc_color_value(value: &str) -> Option<RgbColor> {
    let value = value.trim_matches(js::whitespace);
    if let Some(hex) = value.strip_prefix('#') {
        if !matches!(hex.len(), 6 | 12) || !hex.bytes().all(|ch| ch.is_ascii_hexdigit()) {
            return None;
        }
        let n = hex.len() / 3;
        return Some(RgbColor::from_channels([
            parse_osc_hex_channel(&hex[..n])?,
            parse_osc_hex_channel(&hex[n..2 * n])?,
            parse_osc_hex_channel(&hex[2 * n..])?,
        ]));
    }
    let prefix = js::regex!(r"^rgba?:", "i").find(value);
    let rgb_value = &value[prefix.map_or(0, |matched| matched.range.end)..];
    let mut channels = rgb_value.split('/');
    Some(RgbColor::from_channels([
        parse_osc_hex_channel(channels.next()?)?,
        parse_osc_hex_channel(channels.next()?)?,
        parse_osc_hex_channel(channels.next()?)?,
    ]))
}

/// Parse an OSC 10, 11, or 4 color reply. The color is absent when the reply has an invalid value.
pub fn parse_osc_color_response(data: &str) -> Option<OscColorResponse> {
    let matched = js::regex!(
        r"^\x1b\](?:(1[01])|4;(\d{1,3}));([^\x07\x1b]*)(?:\x07|\x1b\\)$",
        "i"
    )
    .find(data)?;
    let target = match matched.group(1).map(|range| &data[range]) {
        Some("10") => OscColorTarget::Foreground,
        Some("11") => OscColorTarget::Background,
        _ => OscColorTarget::Index(data[matched.group(2)?].parse().ok()?),
    };
    Some(OscColorResponse {
        target,
        rgb: parse_osc_color_value(&data[matched.group(3)?]),
    })
}

pub fn parse_terminal_color_scheme_report(data: &str) -> Option<TerminalColorScheme> {
    let matched = js::regex!(r"^(?:\x1b\[\?997;(1|2)n)+$", "").find(data)?;
    match &data[matched.group(1)?] {
        "2" => Some(TerminalColorScheme::Light),
        _ => Some(TerminalColorScheme::Dark),
    }
}

pub mod bridge {
    use super::*;

    pub fn parse_osc_color_response(data: String) -> Result<Option<Value>, String> {
        Ok(super::parse_osc_color_response(&data).map(|response| {
            let target = match response.target {
                OscColorTarget::Foreground => json!("foreground"),
                OscColorTarget::Background => json!("background"),
                OscColorTarget::Index(index) => json!(index),
            };
            json!({ "target": target, "rgb": response.rgb.map_or_else(js::undefined, RgbColor::to_json) })
        }))
    }

    pub fn parse_terminal_color_scheme_report(data: String) -> Result<Option<String>, String> {
        Ok(
            super::parse_terminal_color_scheme_report(&data).map(|scheme| match scheme {
                TerminalColorScheme::Dark => "dark".into(),
                TerminalColorScheme::Light => "light".into(),
            }),
        )
    }
}
