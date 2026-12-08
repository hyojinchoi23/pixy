//! JS bindings for `packages/tui/src/colors.ts`: generated from the signatures in `port.rs` by rust-anything.
//! Regenerate with `rust-anything refresh` after changing them.

use napi_derive::napi;

pub mod js;
pub mod port;
pub mod wire;

#[allow(unused_imports)]
use serde_json::Value;
pub mod utf16;

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".into())
}

#[allow(dead_code)]
fn run<T>(f: impl FnOnce() -> Result<T, String>) -> napi::Result<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(result) => result.map_err(napi::Error::from_reason),
        Err(payload) => Err(napi::Error::from_reason(format!(
            "Rust panic: {}",
            panic_message(&*payload)
        ))),
    }
}

/// `indexedColor`.
#[napi(js_name = "indexedColor")]
pub fn indexed_color(index: f64) -> napi::Result<String> {
    run(move || {
        let out = port::indexed_color(index)?;
        crate::js::to_json(&out)
    })
}

/// `rgbColor`.
#[napi(js_name = "rgbColor")]
pub fn rgb_color(red: String, green: String, blue: String) -> napi::Result<String> {
    run(move || {
        let red = crate::js::from_json(&red)?;
        let green = crate::js::from_json(&green)?;
        let blue = crate::js::from_json(&blue)?;
        let out = port::rgb_color(red, green, blue)?;
        crate::js::to_json(&out)
    })
}

/// `oklchColor`.
#[napi(js_name = "oklchColor")]
pub fn oklch_color(l: f64, c: f64, h: f64) -> napi::Result<String> {
    run(move || {
        let out = port::oklch_color(l, c, h)?;
        crate::js::to_json(&out)
    })
}

/// `okhslColor`.
#[napi(js_name = "okhslColor")]
pub fn okhsl_color(h: f64, s: f64, l: f64) -> napi::Result<String> {
    run(move || {
        let out = port::okhsl_color(h, s, l)?;
        crate::js::to_json(&out)
    })
}

/// `colorToOkhsl`.
#[napi(js_name = "colorToOkhsl")]
pub fn color_to_okhsl(color: String) -> napi::Result<String> {
    run(move || {
        let color = crate::js::from_json(&color)?;
        let out = port::color_to_okhsl(color)?;
        crate::js::to_json(&out)
    })
}

/// `parseColor`.
#[napi(js_name = "parseColor")]
pub fn parse_color(value: String) -> napi::Result<String> {
    run(move || {
        let value = crate::js::from_json(&value)?;
        let out = port::parse_color(value)?;
        crate::js::to_json(&out)
    })
}

/// `colorToRgb`.
#[napi(js_name = "colorToRgb")]
pub fn color_to_rgb(color: String) -> napi::Result<String> {
    run(move || {
        let color = crate::js::from_json(&color)?;
        let out = port::color_to_rgb(color)?;
        crate::js::to_json(&out)
    })
}

/// `colorToOklch`.
#[napi(js_name = "colorToOklch")]
pub fn color_to_oklch(color: String) -> napi::Result<String> {
    run(move || {
        let color = crate::js::from_json(&color)?;
        let out = port::color_to_oklch(color)?;
        crate::js::to_json(&out)
    })
}

/// `colorToHex`.
#[napi(js_name = "colorToHex")]
pub fn color_to_hex(color: String) -> napi::Result<String> {
    run(move || {
        let color = crate::js::from_json(&color)?;
        let out = port::color_to_hex(color)?;
        Ok(out)
    })
}

/// `mixColors`.
#[napi(js_name = "mixColors")]
pub fn mix_colors(
    first: String,
    second: String,
    amount: f64,
    space: Option<String>,
) -> napi::Result<String> {
    run(move || {
        let first = crate::js::from_json(&first)?;
        let second = crate::js::from_json(&second)?;
        let out = port::mix_colors(first, second, amount, space)?;
        crate::js::to_json(&out)
    })
}

/// `foregroundAnsi`.
#[napi(js_name = "foregroundAnsi")]
pub fn foreground_ansi(color: String, mode: String) -> napi::Result<String> {
    run(move || {
        let color = crate::js::from_json(&color)?;
        let out = port::foreground_ansi(color, mode)?;
        Ok(out)
    })
}

/// `backgroundAnsi`.
#[napi(js_name = "backgroundAnsi")]
pub fn background_ansi(color: String, mode: String) -> napi::Result<String> {
    run(move || {
        let color = crate::js::from_json(&color)?;
        let out = port::background_ansi(color, mode)?;
        Ok(out)
    })
}

/// `styleText`.
#[napi(js_name = "styleText")]
pub fn style_text(text: String, options: String, mode: String) -> napi::Result<String> {
    run(move || {
        let options = crate::js::from_json(&options)?;
        let out = port::style_text(text, options, mode)?;
        Ok(out)
    })
}

/// `styleTextWithAnsi`.
#[napi(js_name = "styleTextWithAnsi")]
pub fn style_text_with_ansi(
    text: String,
    fg_ansi: Option<String>,
    bg_ansi: Option<String>,
    options: String,
) -> napi::Result<String> {
    run(move || {
        let options = crate::js::from_json(&options)?;
        let out = port::style_text_with_ansi(text, fg_ansi, bg_ansi, options)?;
        Ok(out)
    })
}

// ---- the binary wire ------------------------------------------------------------------------

type WireBuffers = (
    napi::bindgen_prelude::Uint8Array,
    napi::bindgen_prelude::Uint8Array,
    napi::bindgen_prelude::Uint32Array,
);

thread_local! {
    static WIRE: std::cell::RefCell<Option<WireBuffers>> = const { std::cell::RefCell::new(None) };
    static PENDING: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    static SCRATCH: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Registers the argument, result and argument-length buffers `index.cjs` uses.
#[napi(js_name = "rustAnythingWireInit")]
pub fn rust_anything_wire_init(
    input: napi::bindgen_prelude::Uint8Array,
    output: napi::bindgen_prelude::Uint8Array,
    len: napi::bindgen_prelude::Uint32Array,
) {
    WIRE.with(|w| *w.borrow_mut() = Some((input, output, len)));
}

/// Copies a result that did not fit into the (now larger) result buffer.
#[napi(js_name = "rustAnythingWireFlush")]
pub fn rust_anything_wire_flush() -> f64 {
    let bytes = PENDING.with(|p| std::mem::take(&mut *p.borrow_mut()));
    WIRE.with(|w| {
        let mut w = w.borrow_mut();
        let Some((_, output, _)) = w.as_mut() else {
            return -1.0;
        };
        // SAFETY: the call is synchronous; JS does not touch `output` until it returns.
        let out = unsafe { output.as_mut() };
        let n = bytes.len().min(out.len());
        out[..n].copy_from_slice(&bytes[..n]);
        n as f64
    })
}

/// Reads the argument bytes (`wLen[0]` of them), runs `f`, and writes its result; a negative
/// return is the size of a result that did not fit, kept for `rustAnythingWireFlush`.
fn wire_io(
    f: impl FnOnce(&mut wire::Reader, &mut wire::Writer) -> Result<(), String>,
) -> napi::Result<f64> {
    WIRE.with(|cell| {
        let mut guard = cell.borrow_mut();
        let Some((input, output, len)) = guard.as_mut() else {
            return Err(napi::Error::from_reason(
                "rust-anything: the wire buffers are not registered",
            ));
        };
        let len = (len.first().copied().unwrap_or(0) as usize).min(input.len());
        let mut w = wire::Writer(SCRATCH.with(|s| std::mem::take(&mut *s.borrow_mut())));
        w.0.clear();
        let result = run(|| f(&mut wire::Reader::new(&input[..len]), &mut w));
        let keep = |w: wire::Writer| SCRATCH.with(|s| *s.borrow_mut() = w.0);
        match result {
            // A result of another shape than the TS type: JS runs the call through JSON.
            Err(e) if e.reason.starts_with(wire::MISMATCH) => {
                keep(w);
                return Ok(f64::NAN);
            }
            Err(e) => {
                keep(w);
                let mut m = wire::Writer::default();
                m.string16(&e.reason);
                // SAFETY: the call is synchronous; JS does not touch `output` until it returns.
                let out = unsafe { output.as_mut() };
                if m.0.len() > out.len() {
                    return Err(e);
                }
                out[..m.0.len()].copy_from_slice(&m.0);
                return Ok(f64::INFINITY);
            }
            Ok(()) => {}
        }
        // SAFETY: the call is synchronous; JS does not touch `output` until it returns.
        let out = unsafe { output.as_mut() };
        let n = w.0.len();
        if n > out.len() {
            PENDING.with(|p| *p.borrow_mut() = w.0);
            return Ok(-(n as f64));
        }
        out[..n].copy_from_slice(&w.0);
        keep(w);
        Ok(n as f64)
    })
}

static S_INDEXED_COLOR_OUT: wire::Schema =
    wire::Schema::Obj(&[("kind", wire::Schema::Str16), ("index", wire::Schema::Num)]);

/// `indexedColor` over the binary wire.
#[napi(js_name = "indexedColorWire")]
pub fn indexed_color_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let index: f64 = r.f64()?;
        let out = &port::indexed_color(index)?;
        wire::write_value(w, out, &S_INDEXED_COLOR_OUT)?;
        Ok(())
    })
}

static S_RGB_COLOR_0: wire::Schema = wire::Schema::Dyn;
static S_RGB_COLOR_1: wire::Schema = wire::Schema::Dyn;
static S_RGB_COLOR_2: wire::Schema = wire::Schema::Dyn;
static S_RGB_COLOR_OUT: wire::Schema = wire::Schema::Obj(&[
    ("kind", wire::Schema::Str16),
    ("r", wire::Schema::Num),
    ("g", wire::Schema::Num),
    ("b", wire::Schema::Num),
]);

/// `rgbColor` over the binary wire.
#[napi(js_name = "rgbColorWire")]
pub fn rgb_color_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let red: serde_json::Value = wire::read_value(r, &S_RGB_COLOR_0)?;
        let green: serde_json::Value = wire::read_value(r, &S_RGB_COLOR_1)?;
        let blue: serde_json::Value = wire::read_value(r, &S_RGB_COLOR_2)?;
        let out = &port::rgb_color(red, green, blue)?;
        wire::write_value(w, out, &S_RGB_COLOR_OUT)?;
        Ok(())
    })
}

static S_OKLCH_COLOR_OUT: wire::Schema = wire::Schema::Obj(&[
    ("kind", wire::Schema::Str16),
    ("l", wire::Schema::Num),
    ("c", wire::Schema::Num),
    ("h", wire::Schema::Num),
]);

/// `oklchColor` over the binary wire.
#[napi(js_name = "oklchColorWire")]
pub fn oklch_color_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let l: f64 = r.f64()?;
        let c: f64 = r.f64()?;
        let h: f64 = r.f64()?;
        let out = &port::oklch_color(l, c, h)?;
        wire::write_value(w, out, &S_OKLCH_COLOR_OUT)?;
        Ok(())
    })
}

static S_OKHSL_COLOR_OUT: wire::Schema = wire::Schema::Obj(&[
    ("kind", wire::Schema::Str16),
    ("r", wire::Schema::Num),
    ("g", wire::Schema::Num),
    ("b", wire::Schema::Num),
]);

/// `okhslColor` over the binary wire.
#[napi(js_name = "okhslColorWire")]
pub fn okhsl_color_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let h: f64 = r.f64()?;
        let s: f64 = r.f64()?;
        let l: f64 = r.f64()?;
        let out = &port::okhsl_color(h, s, l)?;
        wire::write_value(w, out, &S_OKHSL_COLOR_OUT)?;
        Ok(())
    })
}

static S_COLOR_TO_OKHSL_0: wire::Schema = wire::Schema::Dyn;
static S_COLOR_TO_OKHSL_OUT: wire::Schema = wire::Schema::Obj(&[
    ("h", wire::Schema::Num),
    ("s", wire::Schema::Num),
    ("l", wire::Schema::Num),
]);

/// `colorToOkhsl` over the binary wire.
#[napi(js_name = "colorToOkhslWire")]
pub fn color_to_okhsl_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let color: serde_json::Value = wire::read_value(r, &S_COLOR_TO_OKHSL_0)?;
        let out = &port::color_to_okhsl(color)?;
        wire::write_value(w, out, &S_COLOR_TO_OKHSL_OUT)?;
        Ok(())
    })
}

static S_PARSE_COLOR_0: wire::Schema = wire::Schema::Dyn;
static S_PARSE_COLOR_OUT: wire::Schema = wire::Schema::Dyn;

/// `parseColor` over the binary wire.
#[napi(js_name = "parseColorWire")]
pub fn parse_color_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let value: serde_json::Value = wire::read_value(r, &S_PARSE_COLOR_0)?;
        let out = &port::parse_color(value)?;
        wire::write_value(w, out, &S_PARSE_COLOR_OUT)?;
        Ok(())
    })
}

static S_COLOR_TO_OKLCH_0: wire::Schema = wire::Schema::Dyn;
static S_COLOR_TO_OKLCH_OUT: wire::Schema = wire::Schema::Obj(&[
    ("l", wire::Schema::Num),
    ("c", wire::Schema::Num),
    ("h", wire::Schema::Num),
]);

/// `colorToOklch` over the binary wire.
#[napi(js_name = "colorToOklchWire")]
pub fn color_to_oklch_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let color: serde_json::Value = wire::read_value(r, &S_COLOR_TO_OKLCH_0)?;
        let out = &port::color_to_oklch(color)?;
        wire::write_value(w, out, &S_COLOR_TO_OKLCH_OUT)?;
        Ok(())
    })
}

static S_COLOR_TO_HEX_0: wire::Schema = wire::Schema::Dyn;

/// `colorToHex` over the binary wire.
#[napi(js_name = "colorToHexWire")]
pub fn color_to_hex_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let color: serde_json::Value = wire::read_value(r, &S_COLOR_TO_HEX_0)?;
        let out = &port::color_to_hex(color)?;
        w.string16(out);
        Ok(())
    })
}

static S_MIX_COLORS_0: wire::Schema = wire::Schema::Dyn;
static S_MIX_COLORS_1: wire::Schema = wire::Schema::Dyn;
static S_MIX_COLORS_OUT: wire::Schema = wire::Schema::Dyn;

/// `mixColors` over the binary wire.
#[napi(js_name = "mixColorsWire")]
pub fn mix_colors_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let first: serde_json::Value = wire::read_value(r, &S_MIX_COLORS_0)?;
        let second: serde_json::Value = wire::read_value(r, &S_MIX_COLORS_1)?;
        let amount: f64 = r.f64()?;
        let space: Option<String> = r.opt_js(|r| r.string16())?;
        let out = &port::mix_colors(first, second, amount, space)?;
        wire::write_value(w, out, &S_MIX_COLORS_OUT)?;
        Ok(())
    })
}

static S_FOREGROUND_ANSI_0: wire::Schema = wire::Schema::Dyn;

/// `foregroundAnsi` over the binary wire.
#[napi(js_name = "foregroundAnsiWire")]
pub fn foreground_ansi_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let color: serde_json::Value = wire::read_value(r, &S_FOREGROUND_ANSI_0)?;
        let mode: String = r.string16()?;
        let out = &port::foreground_ansi(color, mode)?;
        w.string16(out);
        Ok(())
    })
}

static S_BACKGROUND_ANSI_0: wire::Schema = wire::Schema::Dyn;

/// `backgroundAnsi` over the binary wire.
#[napi(js_name = "backgroundAnsiWire")]
pub fn background_ansi_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let color: serde_json::Value = wire::read_value(r, &S_BACKGROUND_ANSI_0)?;
        let mode: String = r.string16()?;
        let out = &port::background_ansi(color, mode)?;
        w.string16(out);
        Ok(())
    })
}

static S_STYLE_TEXT_1: wire::Schema = wire::Schema::Dyn;

/// `styleText` over the binary wire.
#[napi(js_name = "styleTextWire")]
pub fn style_text_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let text: String = r.string16()?;
        let options: serde_json::Value = wire::read_value(r, &S_STYLE_TEXT_1)?;
        let mode: String = r.string16()?;
        let out = &port::style_text(text, options, mode)?;
        w.string16(out);
        Ok(())
    })
}

static S_STYLE_TEXT_WITH_ANSI_3: wire::Schema = wire::Schema::Dyn;

/// `styleTextWithAnsi` over the binary wire.
#[napi(js_name = "styleTextWithAnsiWire")]
pub fn style_text_with_ansi_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let text: String = r.string16()?;
        let fg_ansi: Option<String> = r.opt_js(|r| r.string16())?;
        let bg_ansi: Option<String> = r.opt_js(|r| r.string16())?;
        let options: serde_json::Value = wire::read_value(r, &S_STYLE_TEXT_WITH_ANSI_3)?;
        let out = &port::style_text_with_ansi(text, fg_ansi, bg_ansi, options)?;
        w.string16(out);
        Ok(())
    })
}
