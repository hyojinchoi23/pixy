//! JS bindings for `packages/tui/src/oklab.ts`: generated from the signatures in `port.rs` by rust-anything.
//! Regenerate with `rust-anything refresh` after changing them.

use napi_derive::napi;

pub mod js;
pub mod port;
pub mod wire;

#[allow(unused_imports)]
use serde_json::Value;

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

/// `oklabToOkhslLightness`.
#[napi(js_name = "oklabToOkhslLightness")]
pub fn oklab_to_okhsl_lightness(x: f64) -> napi::Result<f64> {
    run(move || {
        let out = port::oklab_to_okhsl_lightness(x)?;
        Ok(out)
    })
}

/// `oklabToLinearSrgb`.
#[napi(js_name = "oklabToLinearSrgb")]
pub fn oklab_to_linear_srgb(lab: String) -> napi::Result<String> {
    run(move || {
        let lab = crate::js::from_json(&lab)?;
        let out = port::oklab_to_linear_srgb(lab)?;
        crate::js::to_json(&out)
    })
}

/// `rgbToOklab`.
#[napi(js_name = "rgbToOklab")]
pub fn rgb_to_oklab(arg0: String) -> napi::Result<String> {
    run(move || {
        let arg0 = crate::js::from_json(&arg0)?;
        let out = port::rgb_to_oklab(arg0)?;
        crate::js::to_json(&out)
    })
}

/// `linearSrgbToRgb`.
#[napi(js_name = "linearSrgbToRgb")]
pub fn linear_srgb_to_rgb(linear: String) -> napi::Result<String> {
    run(move || {
        let linear = crate::js::from_json(&linear)?;
        let out = port::linear_srgb_to_rgb(linear)?;
        crate::js::to_json(&out)
    })
}

/// `okhslToRgb`.
#[napi(js_name = "okhslToRgb")]
pub fn okhsl_to_rgb(hue: f64, saturation: f64, lightness: f64) -> napi::Result<String> {
    run(move || {
        let out = port::okhsl_to_rgb(hue, saturation, lightness)?;
        crate::js::to_json(&out)
    })
}

/// `rgbToOkhsl`.
#[napi(js_name = "rgbToOkhsl")]
pub fn rgb_to_okhsl(rgb: String) -> napi::Result<String> {
    run(move || {
        let rgb = crate::js::from_json(&rgb)?;
        let out = port::rgb_to_okhsl(rgb)?;
        crate::js::to_json(&out)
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

/// `oklabToOkhslLightness` over the binary wire.
#[napi(js_name = "oklabToOkhslLightnessWire")]
pub fn oklab_to_okhsl_lightness_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let x: f64 = r.f64()?;
        let out = &port::oklab_to_okhsl_lightness(x)?;
        w.f64(*out);
        Ok(())
    })
}

static S_OKLAB_TO_LINEAR_SRGB_0: wire::Schema = wire::Schema::Dyn;
static S_OKLAB_TO_LINEAR_SRGB_OUT: wire::Schema = wire::Schema::Dyn;

/// `oklabToLinearSrgb` over the binary wire.
#[napi(js_name = "oklabToLinearSrgbWire")]
pub fn oklab_to_linear_srgb_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let lab: serde_json::Value = wire::read_value(r, &S_OKLAB_TO_LINEAR_SRGB_0)?;
        let out = &port::oklab_to_linear_srgb(lab)?;
        wire::write_value(w, out, &S_OKLAB_TO_LINEAR_SRGB_OUT)?;
        Ok(())
    })
}

static S_RGB_TO_OKLAB_0: wire::Schema = wire::Schema::Dyn;
static S_RGB_TO_OKLAB_OUT: wire::Schema = wire::Schema::Dyn;

/// `rgbToOklab` over the binary wire.
#[napi(js_name = "rgbToOklabWire")]
pub fn rgb_to_oklab_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let arg0: serde_json::Value = wire::read_value(r, &S_RGB_TO_OKLAB_0)?;
        let out = &port::rgb_to_oklab(arg0)?;
        wire::write_value(w, out, &S_RGB_TO_OKLAB_OUT)?;
        Ok(())
    })
}

static S_LINEAR_SRGB_TO_RGB_0: wire::Schema = wire::Schema::Dyn;
static S_LINEAR_SRGB_TO_RGB_OUT: wire::Schema = wire::Schema::Obj(&[
    ("r", wire::Schema::Num),
    ("g", wire::Schema::Num),
    ("b", wire::Schema::Num),
]);

/// `linearSrgbToRgb` over the binary wire.
#[napi(js_name = "linearSrgbToRgbWire")]
pub fn linear_srgb_to_rgb_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let linear: serde_json::Value = wire::read_value(r, &S_LINEAR_SRGB_TO_RGB_0)?;
        let out = &port::linear_srgb_to_rgb(linear)?;
        wire::write_value(w, out, &S_LINEAR_SRGB_TO_RGB_OUT)?;
        Ok(())
    })
}

static S_OKHSL_TO_RGB_OUT: wire::Schema = wire::Schema::Obj(&[
    ("r", wire::Schema::Num),
    ("g", wire::Schema::Num),
    ("b", wire::Schema::Num),
]);

/// `okhslToRgb` over the binary wire.
#[napi(js_name = "okhslToRgbWire")]
pub fn okhsl_to_rgb_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let hue: f64 = r.f64()?;
        let saturation: f64 = r.f64()?;
        let lightness: f64 = r.f64()?;
        let out = &port::okhsl_to_rgb(hue, saturation, lightness)?;
        wire::write_value(w, out, &S_OKHSL_TO_RGB_OUT)?;
        Ok(())
    })
}

static S_RGB_TO_OKHSL_0: wire::Schema = wire::Schema::Dyn;
static S_RGB_TO_OKHSL_OUT: wire::Schema = wire::Schema::Obj(&[
    ("h", wire::Schema::Num),
    ("s", wire::Schema::Num),
    ("l", wire::Schema::Num),
]);

/// `rgbToOkhsl` over the binary wire.
#[napi(js_name = "rgbToOkhslWire")]
pub fn rgb_to_okhsl_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let rgb: serde_json::Value = wire::read_value(r, &S_RGB_TO_OKHSL_0)?;
        let out = &port::rgb_to_okhsl(rgb)?;
        wire::write_value(w, out, &S_RGB_TO_OKHSL_OUT)?;
        Ok(())
    })
}
