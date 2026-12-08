//! JS bindings for `packages/tui/src/keys.ts`: generated from the signatures in `port.rs` by rust-anything.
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

/// `isKittyProtocolActive`.
#[napi(js_name = "isKittyProtocolActive")]
pub fn is_kitty_protocol_active() -> napi::Result<bool> {
    run(move || {
        let out = port::is_kitty_protocol_active()?;
        Ok(out)
    })
}

/// `isKeyRelease`.
#[napi(js_name = "isKeyRelease")]
pub fn is_key_release(data: String) -> napi::Result<bool> {
    run(move || {
        let out = port::is_key_release(data)?;
        Ok(out)
    })
}

/// `isKeyRepeat`.
#[napi(js_name = "isKeyRepeat")]
pub fn is_key_repeat(data: String) -> napi::Result<bool> {
    run(move || {
        let out = port::is_key_repeat(data)?;
        Ok(out)
    })
}

/// `parseKey`.
#[napi(js_name = "parseKey")]
pub fn parse_key(data: String) -> napi::Result<napi::bindgen_prelude::Either<String, ()>> {
    run(move || {
        let out = port::parse_key(data)?;
        Ok(out.map_or(
            napi::bindgen_prelude::Either::B(()),
            napi::bindgen_prelude::Either::A,
        ))
    })
}

/// `decodeKittyPrintable`.
#[napi(js_name = "decodeKittyPrintable")]
pub fn decode_kitty_printable(data: String) -> napi::Result<String> {
    run(move || {
        let out = port::decode_kitty_printable(data)?;
        crate::js::to_json(&out)
    })
}

/// `decodePrintableKey`.
#[napi(js_name = "decodePrintableKey")]
pub fn decode_printable_key(data: String) -> napi::Result<String> {
    run(move || {
        let out = port::decode_printable_key(data)?;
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

/// `isKittyProtocolActive` over the binary wire.
#[napi(js_name = "isKittyProtocolActiveWire")]
pub fn is_kitty_protocol_active_wire() -> napi::Result<f64> {
    wire_io(|_r, w| {
        let out = &port::is_kitty_protocol_active()?;
        w.bool(*out);
        Ok(())
    })
}

/// `isKeyRelease` over the binary wire.
#[napi(js_name = "isKeyReleaseWire")]
pub fn is_key_release_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let data: String = r.string16()?;
        let out = &port::is_key_release(data)?;
        w.bool(*out);
        Ok(())
    })
}

/// `isKeyRepeat` over the binary wire.
#[napi(js_name = "isKeyRepeatWire")]
pub fn is_key_repeat_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let data: String = r.string16()?;
        let out = &port::is_key_repeat(data)?;
        w.bool(*out);
        Ok(())
    })
}

/// `parseKey` over the binary wire.
#[napi(js_name = "parseKeyWire")]
pub fn parse_key_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let data: String = r.string16()?;
        let out = &port::parse_key(data)?;
        match out {
            Some(x0) => {
                w.tag(1);
                w.string16(x0);
            }
            None => w.tag(0),
        }
        Ok(())
    })
}

static S_DECODE_KITTY_PRINTABLE_OUT: wire::Schema = wire::Schema::OptJs(&wire::Schema::Str16);

/// `decodeKittyPrintable` over the binary wire.
#[napi(js_name = "decodeKittyPrintableWire")]
pub fn decode_kitty_printable_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let data: String = r.string16()?;
        let out = &port::decode_kitty_printable(data)?;
        match out {
            Some(x0) => {
                w.tag(1);
                wire::write_value(w, x0, S_DECODE_KITTY_PRINTABLE_OUT.inner())?;
            }
            None => w.tag(0),
        }
        Ok(())
    })
}

static S_DECODE_PRINTABLE_KEY_OUT: wire::Schema = wire::Schema::OptJs(&wire::Schema::Str16);

/// `decodePrintableKey` over the binary wire.
#[napi(js_name = "decodePrintableKeyWire")]
pub fn decode_printable_key_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let data: String = r.string16()?;
        let out = &port::decode_printable_key(data)?;
        match out {
            Some(x0) => {
                w.tag(1);
                wire::write_value(w, x0, S_DECODE_PRINTABLE_KEY_OUT.inner())?;
            }
            None => w.tag(0),
        }
        Ok(())
    })
}
