//! JS bindings for `packages/schema/src/checks.ts`: generated from the signatures in `port.rs` by rust-anything.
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

/// `ALWAYS`.
#[napi(js_name = "ALWAYS")]
pub fn always() -> napi::Result<bool> {
    run(move || {
        let out = port::always()?;
        Ok(out)
    })
}

/// `NEVER`.
#[napi(js_name = "NEVER")]
pub fn never() -> napi::Result<bool> {
    run(move || {
        let out = port::never()?;
        Ok(out)
    })
}

/// `IS_ARRAY`.
#[napi(js_name = "IS_ARRAY")]
pub fn is_array(v: String) -> napi::Result<bool> {
    run(move || {
        let v = crate::js::from_json(&v)?;
        let out = port::is_array(v)?;
        Ok(out)
    })
}

/// `IS_OBJECT`.
#[napi(js_name = "IS_OBJECT")]
pub fn is_object(v: String) -> napi::Result<bool> {
    run(move || {
        let v = crate::js::from_json(&v)?;
        let out = port::is_object(v)?;
        Ok(out)
    })
}

/// `typeMask`.
#[napi(js_name = "typeMask")]
pub fn type_mask(types: String) -> napi::Result<f64> {
    run(move || {
        let types = crate::js::from_json(&types)?;
        let out = port::type_mask(types)?;
        Ok(out)
    })
}

/// `codePoints`.
#[napi(js_name = "codePoints")]
pub fn code_points(s: String) -> napi::Result<f64> {
    run(move || {
        let s = crate::js::from_json(&s)?;
        let out = port::code_points(s)?;
        Ok(out)
    })
}

/// `isMultiple`.
#[napi(js_name = "isMultiple")]
pub fn is_multiple(v: String, d: String) -> napi::Result<bool> {
    run(move || {
        let v = crate::js::from_json(&v)?;
        let d = crate::js::from_json(&d)?;
        let out = port::is_multiple(v, d)?;
        Ok(out)
    })
}

/// `uniqueCheck`.
#[napi(js_name = "uniqueCheck")]
pub fn unique_check(v: String) -> napi::Result<bool> {
    run(move || {
        let v = crate::js::from_json(&v)?;
        let out = port::unique_check(v)?;
        Ok(out)
    })
}

/// `deepEqual`.
#[napi(js_name = "deepEqual")]
pub fn deep_equal(a: String, b: String) -> napi::Result<bool> {
    run(move || {
        let a = crate::js::from_json(&a)?;
        let b = crate::js::from_json(&b)?;
        let out = port::deep_equal(a, b)?;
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

/// `ALWAYS` over the binary wire.
#[napi(js_name = "ALWAYSWire")]
pub fn always_wire() -> napi::Result<f64> {
    wire_io(|_r, w| {
        let out = &port::always()?;
        wire::write_dyn(w, &serde_json::to_value(out).map_err(|e| e.to_string())?);
        Ok(())
    })
}

/// `NEVER` over the binary wire.
#[napi(js_name = "NEVERWire")]
pub fn never_wire() -> napi::Result<f64> {
    wire_io(|_r, w| {
        let out = &port::never()?;
        wire::write_dyn(w, &serde_json::to_value(out).map_err(|e| e.to_string())?);
        Ok(())
    })
}

static S_IS_ARRAY_0: wire::Schema = wire::Schema::Dyn;

/// `IS_ARRAY` over the binary wire.
#[napi(js_name = "IS_ARRAYWire")]
pub fn is_array_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let v: serde_json::Value = wire::read_value(r, &S_IS_ARRAY_0)?;
        let out = &port::is_array(v)?;
        wire::write_dyn(w, &serde_json::to_value(out).map_err(|e| e.to_string())?);
        Ok(())
    })
}

static S_IS_OBJECT_0: wire::Schema = wire::Schema::Dyn;

/// `IS_OBJECT` over the binary wire.
#[napi(js_name = "IS_OBJECTWire")]
pub fn is_object_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let v: serde_json::Value = wire::read_value(r, &S_IS_OBJECT_0)?;
        let out = &port::is_object(v)?;
        wire::write_dyn(w, &serde_json::to_value(out).map_err(|e| e.to_string())?);
        Ok(())
    })
}

static S_TYPE_MASK_0: wire::Schema = wire::Schema::Dyn;

/// `typeMask` over the binary wire.
#[napi(js_name = "typeMaskWire")]
pub fn type_mask_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let types: serde_json::Value = wire::read_value(r, &S_TYPE_MASK_0)?;
        let out = &port::type_mask(types)?;
        w.f64(*out);
        Ok(())
    })
}

static S_CODE_POINTS_0: wire::Schema = wire::Schema::Dyn;

/// `codePoints` over the binary wire.
#[napi(js_name = "codePointsWire")]
pub fn code_points_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let s: serde_json::Value = wire::read_value(r, &S_CODE_POINTS_0)?;
        let out = &port::code_points(s)?;
        w.f64(*out);
        Ok(())
    })
}

static S_IS_MULTIPLE_0: wire::Schema = wire::Schema::Dyn;
static S_IS_MULTIPLE_1: wire::Schema = wire::Schema::Dyn;

/// `isMultiple` over the binary wire.
#[napi(js_name = "isMultipleWire")]
pub fn is_multiple_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let v: serde_json::Value = wire::read_value(r, &S_IS_MULTIPLE_0)?;
        let d: serde_json::Value = wire::read_value(r, &S_IS_MULTIPLE_1)?;
        let out = &port::is_multiple(v, d)?;
        w.bool(*out);
        Ok(())
    })
}

static S_UNIQUE_CHECK_0: wire::Schema = wire::Schema::Dyn;

/// `uniqueCheck` over the binary wire.
#[napi(js_name = "uniqueCheckWire")]
pub fn unique_check_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let v: serde_json::Value = wire::read_value(r, &S_UNIQUE_CHECK_0)?;
        let out = &port::unique_check(v)?;
        w.bool(*out);
        Ok(())
    })
}

static S_DEEP_EQUAL_0: wire::Schema = wire::Schema::Dyn;
static S_DEEP_EQUAL_1: wire::Schema = wire::Schema::Dyn;

/// `deepEqual` over the binary wire.
#[napi(js_name = "deepEqualWire")]
pub fn deep_equal_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let a: serde_json::Value = wire::read_value(r, &S_DEEP_EQUAL_0)?;
        let b: serde_json::Value = wire::read_value(r, &S_DEEP_EQUAL_1)?;
        let out = &port::deep_equal(a, b)?;
        w.bool(*out);
        Ok(())
    })
}
