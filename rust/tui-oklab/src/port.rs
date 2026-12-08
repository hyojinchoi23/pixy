#![forbid(unsafe_code)]

use pixy_tui::oklab::{self, bridge};
use serde_json::Value;

pub fn oklab_to_okhsl_lightness(x: f64) -> Result<f64, String> {
    Ok(oklab::oklab_to_okhsl_lightness(x))
}

pub fn oklab_to_linear_srgb(lab: Value) -> Result<Value, String> {
    bridge::oklab_to_linear_srgb(lab)
}

pub fn rgb_to_oklab(rgb: Value) -> Result<Value, String> {
    bridge::rgb_to_oklab(rgb)
}

pub fn linear_srgb_to_rgb(linear: Value) -> Result<Value, String> {
    bridge::linear_srgb_to_rgb(linear)
}

pub fn okhsl_to_rgb(hue: f64, saturation: f64, lightness: f64) -> Result<Value, String> {
    bridge::okhsl_to_rgb(hue, saturation, lightness)
}

pub fn rgb_to_okhsl(rgb: Value) -> Result<Value, String> {
    bridge::rgb_to_okhsl(rgb)
}
