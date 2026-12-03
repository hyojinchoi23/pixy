use std::f64::consts::PI;

use crate::{
    js,
    oklab::{self, OkhslChannels, Vector},
    terminal_colors::RgbColor,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OklchChannels {
    pub l: f64,
    pub c: f64,
    pub h: f64,
}

/// A concrete color with a conversion to sRGB.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Color {
    Indexed(f64),
    Rgb(RgbColor),
    Oklch(OklchChannels),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalColorMode {
    Ansi256,
    Truecolor,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ColorMixSpace {
    #[default]
    Oklch,
    Srgb,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextAttributes {
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
    pub strikethrough: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TextStyle {
    pub attributes: TextAttributes,
    pub fg: Option<Color>,
    pub bg: Option<Color>,
}

fn require_finite(value: f64, name: &str) -> Result<(), String> {
    if value.is_finite() {
        Ok(())
    } else {
        Err(format!("{name} must be finite"))
    }
}

fn require_range(value: f64, name: &str, maximum: f64) -> Result<(), String> {
    if (0.0..=maximum).contains(&value) {
        Ok(())
    } else {
        Err(format!(
            "{name} must be between 0 and {maximum}: {}",
            js::number_string(value)
        ))
    }
}

pub fn indexed_color(index: f64) -> Result<Color, String> {
    if index.fract() != 0.0 || !(0.0..=255.0).contains(&index) {
        return Err(format!(
            "ANSI color index must be an integer from 0 to 255: {}",
            js::number_string(index)
        ));
    }
    Ok(Color::Indexed(index))
}

pub fn rgb_color(r: f64, g: f64, b: f64) -> Result<Color, String> {
    for (name, value) in [("r", r), ("g", g), ("b", b)] {
        require_finite(value, name)?;
        require_range(value, name, 255.0)?;
    }
    Ok(Color::Rgb(RgbColor { r, g, b }))
}

pub fn oklch_color(l: f64, c: f64, h: f64) -> Result<Color, String> {
    for (name, value) in [("l", l), ("c", c), ("h", h)] {
        require_finite(value, name)?;
    }
    require_range(l, "l", 1.0)?;
    if c < 0.0 {
        return Err(format!("c must not be negative: {}", js::number_string(c)));
    }
    Ok(Color::Oklch(OklchChannels {
        l,
        c,
        h: ((h % 360.0) + 360.0) % 360.0,
    }))
}

/// Convert an OKHSL color (hue in degrees, saturation and lightness 0-1) to validated sRGB.
pub fn okhsl_color(h: f64, s: f64, l: f64) -> Result<Color, String> {
    for (name, value) in [("h", h), ("s", s), ("l", l)] {
        require_finite(value, name)?;
    }
    require_range(s, "s", 1.0)?;
    require_range(l, "l", 1.0)?;
    let RgbColor { r, g, b } = oklab::okhsl_to_rgb(h, s, l);
    rgb_color(r, g, b)
}

const NUMBER: &str = r"[+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:e[+-]?\d+)?";

pub fn parse_color(value: &str) -> Result<Color, String> {
    if let Some(found) = js::regex!(r"^#([\da-f]{3}|[\da-f]{6})$", "i").find(value)
        && let Some(digits) = found.group(1)
    {
        let digits = &value[digits];
        let channel = |index: usize| {
            if digits.len() == 3 {
                js::parse_radix(&digits[index..index + 1], 16) * 17.0
            } else {
                js::parse_radix(&digits[index * 2..index * 2 + 2], 16)
            }
        };
        return rgb_color(channel(0), channel(1), channel(2));
    }

    let oklch = js::regex!(
        &format!(r"^oklch\(\s*({NUMBER})(%)?\s+({NUMBER})\s+({NUMBER})(?:deg)?\s*\)$"),
        "i"
    );
    if let Some(found) = oklch.find(value) {
        let numeric = |i| {
            found
                .group(i)
                .and_then(|range| value[range].parse::<f64>().ok())
                .unwrap_or(f64::NAN)
        };
        let l = numeric(1) / if found.group(2).is_some() { 100.0 } else { 1.0 };
        return oklch_color(l, numeric(3), numeric(4));
    }

    let okhsl = js::regex!(
        &format!(r"^okhsl\(\s*({NUMBER})(?:deg)?\s+({NUMBER})(%)?\s+({NUMBER})(%)?\s*\)$"),
        "i"
    );
    if let Some(found) = okhsl.find(value) {
        let numeric = |i| {
            found
                .group(i)
                .and_then(|range| value[range].parse::<f64>().ok())
                .unwrap_or(f64::NAN)
        };
        let s = numeric(2) / if found.group(3).is_some() { 100.0 } else { 1.0 };
        let l = numeric(4) / if found.group(5).is_some() { 100.0 } else { 1.0 };
        return okhsl_color(numeric(1), s, l);
    }

    Err(format!("Invalid color value: {value}"))
}

const BASIC_COLORS: [Vector; 16] = [
    [0.0, 0.0, 0.0],
    [128.0, 0.0, 0.0],
    [0.0, 128.0, 0.0],
    [128.0, 128.0, 0.0],
    [0.0, 0.0, 128.0],
    [128.0, 0.0, 128.0],
    [0.0, 128.0, 128.0],
    [192.0, 192.0, 192.0],
    [128.0, 128.0, 128.0],
    [255.0, 0.0, 0.0],
    [0.0, 255.0, 0.0],
    [255.0, 255.0, 0.0],
    [0.0, 0.0, 255.0],
    [255.0, 0.0, 255.0],
    [0.0, 255.0, 255.0],
    [255.0, 255.0, 255.0],
];
const CUBE: [f64; 6] = [0.0, 95.0, 135.0, 175.0, 215.0, 255.0];

fn indexed_to_rgb(index: f64) -> RgbColor {
    let channels = if index < 16.0 {
        if index >= 0.0 && index.fract() == 0.0 {
            BASIC_COLORS[index as usize]
        } else {
            [f64::NAN; 3]
        }
    } else if index < 232.0 {
        let offset = index - 16.0;
        [
            CUBE[(offset / 36.0).floor() as usize],
            CUBE[((offset % 36.0) / 6.0).floor() as usize],
            if offset.fract() == 0.0 {
                CUBE[(offset % 6.0) as usize]
            } else {
                f64::NAN
            },
        ]
    } else {
        [8.0 + (index - 232.0) * 10.0; 3]
    };
    RgbColor::from_channels(channels)
}

fn in_gamut(linear: Vector) -> bool {
    linear
        .into_iter()
        .all(|channel| (-1e-7..=1.0 + 1e-7).contains(&channel))
}

fn oklch_to_rgb(OklchChannels { l, c, h }: OklchChannels) -> RgbColor {
    let radians = h * PI / 180.0;
    let cos = radians.cos();
    let sin = radians.sin();
    let at_chroma = |chroma| oklab::oklab_to_linear_srgb([l, chroma * cos, chroma * sin]);
    let direct = at_chroma(c);
    if in_gamut(direct) {
        return oklab::linear_srgb_to_rgb(direct);
    }

    let mut linear = at_chroma(0.0);
    let (mut low, mut high) = (0.0, c);
    for _ in 0..20 {
        let chroma = (low + high) / 2.0;
        let candidate = at_chroma(chroma);
        if in_gamut(candidate) {
            low = chroma;
            linear = candidate;
        } else {
            high = chroma;
        }
    }
    oklab::linear_srgb_to_rgb(linear)
}

pub fn color_to_rgb(color: Color) -> RgbColor {
    match color {
        Color::Indexed(index) => indexed_to_rgb(index),
        Color::Rgb(color) => color,
        Color::Oklch(color) => oklch_to_rgb(color),
    }
}

pub fn color_to_oklch(color: Color) -> OklchChannels {
    if let Color::Oklch(channels) = color {
        return channels;
    }
    let [l, a, b] = oklab::rgb_to_oklab(color_to_rgb(color));
    OklchChannels {
        l,
        c: js::mantissa_hypot(a, b),
        h: (libm::atan2(b, a) * 180.0 / PI + 360.0) % 360.0,
    }
}

pub fn color_to_okhsl(color: Color) -> OkhslChannels {
    oklab::rgb_to_okhsl(color_to_rgb(color))
}

fn channel_hex(value: f64) -> String {
    let value = js::round(value);
    if !value.is_finite() {
        return js::number_string(value);
    }
    if value < 0.0 {
        format!("-{:x}", value.abs() as u128)
    } else if value < u128::MAX as f64 {
        format!("{:02x}", value as u128)
    } else {
        let bits = value.to_bits();
        let exponent = ((bits >> 52) as usize & 0x7ff) - 1023;
        let significand = (bits & 0x000f_ffff_ffff_ffff) | (1 << 52);
        let extra = exponent - 52;
        format!("{:x}{}", significand << (extra % 4), "0".repeat(extra / 4))
    }
}

pub fn color_to_hex(color: Color) -> String {
    let [r, g, b] = color_to_rgb(color).channels().map(channel_hex);
    format!("#{r}{g}{b}")
}

fn require_mix_amount(amount: f64) -> Result<(), String> {
    require_finite(amount, "amount")?;
    require_range(amount, "amount", 1.0)
}

pub fn mix_colors(
    first: Color,
    second: Color,
    amount: f64,
    space: ColorMixSpace,
) -> Result<Color, String> {
    require_mix_amount(amount)?;
    if space == ColorMixSpace::Srgb {
        let RgbColor { r, g, b } = color_to_rgb(first);
        let second = color_to_rgb(second);
        return rgb_color(
            r + (second.r - r) * amount,
            g + (second.g - g) * amount,
            b + (second.b - b) * amount,
        );
    }
    let a = color_to_oklch(first);
    let b = color_to_oklch(second);
    let first_hue = if a.c < 1e-7 { b.h } else { a.h };
    let second_hue = if b.c < 1e-7 { first_hue } else { b.h };
    let delta = ((second_hue - first_hue + 540.0) % 360.0) - 180.0;
    oklch_color(
        a.l + (b.l - a.l) * amount,
        a.c + (b.c - a.c) * amount,
        first_hue + delta * amount,
    )
}

fn find_closest(values: impl IntoIterator<Item = f64>, target: f64) -> (usize, f64) {
    let mut nearest = (0, 0.0);
    let mut distance = f64::INFINITY;
    for (index, value) in values.into_iter().enumerate() {
        let candidate = (target - value).abs();
        if candidate < distance || index == 0 {
            nearest = (index, value);
            distance = if candidate.is_nan() {
                f64::INFINITY
            } else {
                candidate
            };
        }
    }
    nearest
}

fn color_distance(a: RgbColor, [r, g, b]: Vector) -> f64 {
    let r = a.r - r;
    let g = a.g - g;
    let b = a.b - b;
    r * r * 0.299 + g * g * 0.587 + b * b * 0.114
}

fn rgb_to_ansi256(color: RgbColor) -> usize {
    let [(r_index, r), (g_index, g), (b_index, b)] =
        color.channels().map(|channel| find_closest(CUBE, channel));
    let cube_index = 16 + 36 * r_index + 6 * g_index + b_index;
    let gray = js::round(0.299 * color.r + 0.587 * color.g + 0.114 * color.b);
    let (gray_offset, gray_value) =
        find_closest((0..24).map(|index| 8.0 + f64::from(index) * 10.0), gray);
    let spread = color.r.max(color.g).max(color.b) - color.r.min(color.g).min(color.b);
    if spread < 10.0 && color_distance(color, [gray_value; 3]) < color_distance(color, [r, g, b]) {
        232 + gray_offset
    } else {
        cube_index
    }
}

fn color_ansi(color: Color, mode: TerminalColorMode, layer: u8) -> String {
    if let Color::Indexed(index) = color {
        return format!("\x1b[{layer};5;{}m", js::number_string(index));
    }
    let rgb = color_to_rgb(color);
    if mode == TerminalColorMode::Truecolor {
        let [r, g, b] = rgb
            .channels()
            .map(|channel| js::number_string(js::round(channel)));
        format!("\x1b[{layer};2;{r};{g};{b}m")
    } else {
        format!("\x1b[{layer};5;{}m", rgb_to_ansi256(rgb))
    }
}

pub fn foreground_ansi(color: Color, mode: TerminalColorMode) -> String {
    color_ansi(color, mode, 38)
}

pub fn background_ansi(color: Color, mode: TerminalColorMode) -> String {
    color_ansi(color, mode, 48)
}

pub fn style_text(text: &str, options: TextStyle, mode: TerminalColorMode) -> String {
    let fg = options.fg.map(|color| foreground_ansi(color, mode));
    let bg = options.bg.map(|color| background_ansi(color, mode));
    style_text_with_ansi(text, fg.as_deref(), bg.as_deref(), options.attributes)
}

/// Style text using precomputed terminal color sequences.
pub fn style_text_with_ansi(
    text: &str,
    fg: Option<&str>,
    bg: Option<&str>,
    options: TextAttributes,
) -> String {
    let fg = fg.filter(|value| !value.is_empty());
    let bg = bg.filter(|value| !value.is_empty());
    let formats = [
        (options.bold, "\x1b[1m", ""),
        (options.dim, "\x1b[2m", ""),
        (options.bold || options.dim, "", "\x1b[22m"),
        (options.italic, "\x1b[3m", "\x1b[23m"),
        (options.underline, "\x1b[4m", "\x1b[24m"),
        (options.inverse, "\x1b[7m", "\x1b[27m"),
        (options.strikethrough, "\x1b[9m", "\x1b[29m"),
    ];
    let mut styled = String::new();
    styled.push_str(fg.unwrap_or_default());
    styled.push_str(bg.unwrap_or_default());
    for (enabled, open, _) in formats {
        if enabled {
            styled.push_str(open);
        }
    }
    styled.push_str(text);
    for (enabled, _, close) in formats.into_iter().rev() {
        if enabled {
            styled.push_str(close);
        }
    }
    if bg.is_some() {
        styled.push_str("\x1b[49m");
    }
    if fg.is_some() {
        styled.push_str("\x1b[39m");
    }
    styled
}

pub mod bridge;
