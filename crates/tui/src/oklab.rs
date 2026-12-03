//! Oklab and OKHSL <-> sRGB conversion. `colors.ts` builds its OKLCH, OKHSL, and color mixing on it.
//!
//! Oklab and OKHSL are Björn Ottosson's color spaces; OKHSL's saturation is relative to the sRGB gamut at
//! each hue and lightness. This is a port of his reference implementation (https://bottosson.github.io/posts/colorpicker/),
//! Copyright (c) 2021 Björn Ottosson, used under the MIT license:
//!
//! Permission is hereby granted, free of charge, to any person obtaining a copy of this software and
//! associated documentation files (the "Software"), to deal in the Software without restriction, including
//! without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
//! copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the
//! following conditions: The above copyright notice and this permission notice shall be included in all
//! copies or substantial portions of the Software. THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY
//! KIND, EXPRESS OR IMPLIED.

use std::f64::consts::PI;

use crate::{js, terminal_colors::RgbColor};

pub type Vector = [f64; 3];
type Matrix = [Vector; 3];

const LINEAR_SRGB_TO_LMS: Matrix = [
    [0.4122214694707629, 0.5363325372617349, 0.0514459932675022],
    [0.2119034958178251, 0.6806995506452344, 0.1073969535369405],
    [0.0883024591900564, 0.2817188391361215, 0.6299787016738222],
];
const LMS_TO_LAB: Matrix = [
    [0.210454268309314, 0.793617774702305, -0.0040720430116193],
    [1.9779985324311684, -2.42859224204858, 0.450593709617411],
    [0.0259040424655478, 0.7827717124575296, -0.8086757549230774],
];
const LAB_TO_LMS: Matrix = [
    [1.0, 0.3963377773761749, 0.2158037573099136],
    [1.0, -0.1055613458156586, -0.0638541728258133],
    [1.0, -0.0894841775298119, -1.2914855480194092],
];
const LMS_TO_LINEAR_SRGB: Matrix = [
    [4.076741636075958, -3.307711539258063, 0.2309699031821043],
    [-1.2684379732850315, 2.609757349287688, -0.341319376002657],
    [-0.0041960761386756, -0.7034186179359362, 1.7076146940746117],
];
const SATURATION_FIT: [([f64; 2], [f64; 5]); 3] = [
    (
        [-1.8817031, -0.80936501],
        [1.19086277, 1.76576728, 0.59662641, 0.75515197, 0.56771245],
    ),
    (
        [1.8144408, -1.19445267],
        [0.73956515, -0.45954404, 0.08285427, 0.12541073, -0.14503204],
    ),
    (
        [0.13110758, 1.81333971],
        [1.35733652, -0.00915799, -1.1513021, -0.50559606, 0.00692167],
    ),
];

const K1: f64 = 0.206;
const K2: f64 = 0.03;
const K3: f64 = (1.0 + K1) / (1.0 + K2);

fn dot(row: Vector, [x, y, z]: Vector) -> f64 {
    row[0] * x + row[1] * y + row[2] * z
}

fn multiply(matrix: Matrix, values: Vector) -> Vector {
    matrix.map(|row| dot(row, values))
}

/// Oklab lightness to OKHSL lightness.
pub fn oklab_to_okhsl_lightness(x: f64) -> f64 {
    0.5 * (K3 * x - K1 + ((K3 * x - K1).powi(2) + 4.0 * K2 * K3 * x).sqrt())
}

fn okhsl_to_oklab_lightness(x: f64) -> f64 {
    (x * x + K1 * x) / (K3 * (x + K2))
}

fn linear_to_srgb(value: f64) -> f64 {
    if value > 0.0031308 {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    } else {
        12.92 * value
    }
}

fn srgb_to_linear(value: f64) -> f64 {
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

/// Oklab [L, a, b] to linear sRGB [r, g, b], which can leave the gamut.
pub fn oklab_to_linear_srgb(lab: Vector) -> Vector {
    multiply(
        LMS_TO_LINEAR_SRGB,
        multiply(LAB_TO_LMS, lab).map(|value| value.powf(3.0)),
    )
}

fn linear_srgb_to_oklab(rgb: Vector) -> Vector {
    multiply(LMS_TO_LAB, multiply(LINEAR_SRGB_TO_LMS, rgb).map(js::cbrt))
}

/// sRGB channels (0-255) to Oklab [L, a, b].
pub fn rgb_to_oklab(rgb: RgbColor) -> Vector {
    linear_srgb_to_oklab(
        rgb.channels()
            .map(|channel| srgb_to_linear(channel / 255.0)),
    )
}

fn round_srgb(value: f64) -> f64 {
    let value = linear_to_srgb(value);
    if value <= 0.0 {
        0.0
    } else {
        js::round(value.clamp(0.0, 1.0) * 255.0)
    }
}

/// Linear sRGB [r, g, b] (0-1) to rounded, clipped sRGB channels (0-255).
pub fn linear_srgb_to_rgb(linear: Vector) -> RgbColor {
    RgbColor::from_channels(linear.map(round_srgb))
}

fn lms_slopes(a: f64, b: f64) -> Vector {
    LAB_TO_LMS.map(|row| row[1] * a + row[2] * b)
}

fn derivatives(base: Vector, slopes: Vector) -> (Vector, Vector, Vector) {
    (
        base.map(|value| value.powf(3.0)),
        std::array::from_fn(|index| 3.0 * slopes[index] * base[index].powi(2)),
        std::array::from_fn(|index| 6.0 * slopes[index].powi(2) * base[index]),
    )
}

fn max_saturation(a: f64, b: f64) -> f64 {
    let channel = SATURATION_FIT
        .iter()
        .position(|([x, y], _)| x * a + y * b > 1.0)
        .unwrap_or(2);
    let [k0, k1, k2, k3, k4] = SATURATION_FIT[channel].1;
    let weights = LMS_TO_LINEAR_SRGB[channel];
    let saturation = k0 + k1 * a + k2 * b + k3 * a * a + k4 * a * b;

    let slopes = lms_slopes(a, b);
    let (cubes, first, second) = derivatives(slopes.map(|k| 1.0 + saturation * k), slopes);
    let f = dot(weights, cubes);
    let f1 = dot(weights, first);
    let f2 = dot(weights, second);
    saturation - (f * f1) / (f1 * f1 - 0.5 * f * f2)
}

fn cusp(a: f64, b: f64) -> (f64, f64) {
    let saturation = max_saturation(a, b);
    let [r, g, b] = oklab_to_linear_srgb([1.0, saturation * a, saturation * b]);
    let lightness = js::cbrt(1.0 / r.max(g).max(b));
    (lightness, lightness * saturation)
}

fn max_chroma(a: f64, b: f64, lightness: f64, (cusp_l, cusp_c): (f64, f64)) -> f64 {
    if lightness <= cusp_l {
        return cusp_c * lightness / cusp_l;
    }
    let t = cusp_c * (lightness - 1.0) / (cusp_l - 1.0);
    let slopes = lms_slopes(a, b);
    let (cubes, first, second) = derivatives(slopes.map(|k| lightness + t * k), slopes);
    let [r, g, b] = LMS_TO_LINEAR_SRGB.map(|row| {
        let f = dot(row, cubes) - 1.0;
        let f1 = dot(row, first);
        let f2 = dot(row, second);
        let u = f1 / (f1 * f1 - 0.5 * f * f2);
        if u >= 0.0 { -f * u } else { f64::MAX }
    });
    t + r.min(g).min(b)
}

fn chroma_stops(l: f64, a: f64, b: f64) -> Vector {
    let (peak_l, peak_c) = cusp(a, b);
    let c_max = max_chroma(a, b, l, (peak_l, peak_c));
    let k = c_max / (l * (peak_c / peak_l)).min((1.0 - l) * (peak_c / (1.0 - peak_l)));
    let mid_s = 0.11516993
        + 1.0
            / (7.4477897
                + 4.1590124 * b
                + a * (-2.19557347
                    + 1.75198401 * b
                    + a * (-2.13704948 - 10.02301043 * b
                        + a * (-4.24894561 + 5.38770819 * b + 4.69891013 * a))));
    let mid_t = 0.11239642
        + 1.0
            / (1.6132032 - 0.68124379 * b
                + a * (0.40370612
                    + 0.90148123 * b
                    + a * (-0.27087943
                        + 0.6122399 * b
                        + a * (0.00299215 - 0.45399568 * b - 0.14661872 * a))));
    let c_mid = 0.9
        * k
        * (1.0 / (1.0 / (l * mid_s).powf(4.0) + 1.0 / ((1.0 - l) * mid_t).powf(4.0)))
            .sqrt()
            .sqrt();
    let c0 = (1.0 / (1.0 / (l * 0.4).powi(2) + 1.0 / ((1.0 - l) * 0.8).powi(2))).sqrt();
    [c0, c_mid, c_max]
}

/// Convert OKHSL (hue in degrees, saturation and lightness 0-1) to rounded sRGB.
pub fn okhsl_to_rgb(hue: f64, saturation: f64, lightness: f64) -> RgbColor {
    let l = okhsl_to_oklab_lightness(lightness);
    let mut lab = [l, 0.0, 0.0];
    if l > 0.0 && l < 1.0 && saturation > 0.0 {
        let angle = 2.0 * PI * (((hue % 360.0) + 360.0) % 360.0) / 360.0;
        let a = angle.cos();
        let b = angle.sin();
        let [c0, c_mid, c_max] = chroma_stops(l, a, b);
        let chroma = if saturation < 0.8 {
            let t = 1.25 * saturation;
            let k1 = 0.8 * c0;
            t * k1 / (1.0 - (1.0 - k1 / c_mid) * t)
        } else {
            let t = 5.0 * (saturation - 0.8);
            let k1 = 0.2 * c_mid.powi(2) * 1.25_f64.powi(2) / c0;
            c_mid + t * k1 / (1.0 - (1.0 - k1 / (c_max - c_mid)) * t)
        };
        lab = [l, chroma * a, chroma * b];
    }
    linear_srgb_to_rgb(oklab_to_linear_srgb(lab))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OkhslChannels {
    pub h: f64,
    pub s: f64,
    pub l: f64,
}

/// Convert sRGB to OKHSL. Hue is in degrees (zero for grays) and saturation and lightness are 0-1.
pub fn rgb_to_okhsl(rgb: RgbColor) -> OkhslChannels {
    let [l, a, b] = rgb_to_oklab(rgb);
    let chroma = js::mantissa_hypot(a, b);
    let lightness = oklab_to_okhsl_lightness(l);
    if chroma < 1e-9 || lightness <= 0.0 || lightness >= 1.0 {
        return OkhslChannels {
            h: 0.0,
            s: 0.0,
            l: lightness,
        };
    }

    let hue = (libm::atan2(b, a) * 180.0 / PI + 360.0) % 360.0;
    let [c0, c_mid, c_max] = chroma_stops(l, a / chroma, b / chroma);
    let saturation = if chroma < c_mid {
        let k1 = 0.8 * c0;
        0.8 * (chroma / (k1 + (1.0 - k1 / c_mid) * chroma))
    } else {
        let k1 = 0.2 * c_mid.powi(2) * 1.25_f64.powi(2) / c0;
        let offset = chroma - c_mid;
        0.8 + 0.2 * (offset / (k1 + (1.0 - k1 / (c_max - c_mid)) * offset))
    };
    OkhslChannels {
        h: hue,
        s: saturation.clamp(0.0, 1.0),
        l: lightness,
    }
}

pub mod bridge {
    use super::*;
    use serde_json::{Value, json};

    pub(crate) fn color(value: &Value) -> Result<RgbColor, String> {
        if value.is_null() {
            return Err(
                "TypeError: Cannot destructure property 'r' of 'object null' as it is null.".into(),
            );
        }
        Ok(RgbColor::from_channels(["r", "g", "b"].map(|name| {
            value.get(name).map_or(f64::NAN, js::to_number)
        })))
    }

    pub(crate) fn okhsl_json(color: OkhslChannels) -> Value {
        json!({ "h": js::number(color.h), "s": js::number(color.s), "l": js::number(color.l) })
    }

    pub fn oklab_to_linear_srgb(value: Value) -> Result<Value, String> {
        let channels = if let Some(items) = value.as_array() {
            std::array::from_fn(|i| items.get(i).map_or(f64::NAN, js::to_number))
        } else if let Some(text) = value.as_str() {
            let mut chars = text.chars();
            std::array::from_fn(|_| {
                chars
                    .next()
                    .map_or(f64::NAN, |c| js::to_number(&Value::String(c.to_string())))
            })
        } else {
            let subject = match &value {
                Value::Null => "object null".into(),
                Value::Bool(_) => format!("boolean {}", js::to_string(&value)),
                _ if js::as_number(&value).is_some() => format!("number {}", js::to_string(&value)),
                _ => "object".into(),
            };
            return Err(format!(
                "TypeError: {subject} is not iterable (cannot read property Symbol(Symbol.iterator))"
            ));
        };
        Ok(Value::from(
            super::oklab_to_linear_srgb(channels)
                .map(js::number)
                .to_vec(),
        ))
    }

    pub fn rgb_to_oklab(value: Value) -> Result<Value, String> {
        Ok(Value::from(
            super::rgb_to_oklab(color(&value)?).map(js::number).to_vec(),
        ))
    }

    pub fn linear_srgb_to_rgb(value: Value) -> Result<Value, String> {
        js::type_error(&value, "map")?;
        let items = value
            .as_array()
            .ok_or("TypeError: linear.map is not a function or its return value is not iterable")?;
        let output = ["r", "g", "b"]
            .into_iter()
            .enumerate()
            .map(|(i, key)| {
                let result = items.get(i).map_or_else(js::undefined, |channel| {
                    js::number(round_srgb(js::to_number(channel)))
                });
                (key.to_string(), result)
            })
            .collect();
        Ok(Value::Object(output))
    }

    pub fn okhsl_to_rgb(hue: f64, saturation: f64, lightness: f64) -> Result<Value, String> {
        Ok(super::okhsl_to_rgb(hue, saturation, lightness).to_json())
    }

    pub fn rgb_to_okhsl(value: Value) -> Result<Value, String> {
        Ok(okhsl_json(super::rgb_to_okhsl(color(&value)?)))
    }
}
