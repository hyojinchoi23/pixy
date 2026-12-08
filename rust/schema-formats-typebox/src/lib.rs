//! JS bindings for `packages/schema/src/formats/typebox/`: generated from the signatures in `port.rs` by rust-anything.
//! Regenerate with `rust-anything refresh` after changing them.

use napi_derive::napi;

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

/// `IsDate`.
#[napi(js_name = "IsDate")]
pub fn is_date(value: String) -> napi::Result<bool> {
    run(move || {
        let out = port::is_date(value)?;
        Ok(out)
    })
}

/// `IsDateTime`.
#[napi(js_name = "IsDateTime")]
pub fn is_date_time(value: String) -> napi::Result<bool> {
    run(move || {
        let out = port::is_date_time(value)?;
        Ok(out)
    })
}

/// `IsDuration`.
#[napi(js_name = "IsDuration")]
pub fn is_duration(value: String) -> napi::Result<bool> {
    run(move || {
        let out = port::is_duration(value)?;
        Ok(out)
    })
}

/// `IsEmail`.
#[napi(js_name = "IsEmail")]
pub fn is_email(value: String) -> napi::Result<bool> {
    run(move || {
        let out = port::is_email(value)?;
        Ok(out)
    })
}

/// `IsHostname`.
#[napi(js_name = "IsHostname")]
pub fn is_hostname(value: String) -> napi::Result<bool> {
    run(move || {
        let out = port::is_hostname(value)?;
        Ok(out)
    })
}

/// `IsIdnEmail`.
#[napi(js_name = "IsIdnEmail")]
pub fn is_idn_email(value: String) -> napi::Result<bool> {
    run(move || {
        let out = port::is_idn_email(value)?;
        Ok(out)
    })
}

/// `IsIdnHostname`.
#[napi(js_name = "IsIdnHostname")]
pub fn is_idn_hostname(value: String) -> napi::Result<bool> {
    run(move || {
        let out = port::is_idn_hostname(value)?;
        Ok(out)
    })
}

/// `IsIPv4`.
#[napi(js_name = "IsIPv4")]
pub fn is_i_pv4(value: String) -> napi::Result<bool> {
    run(move || {
        let out = port::is_i_pv4(value)?;
        Ok(out)
    })
}

/// `IsIPv6`.
#[napi(js_name = "IsIPv6")]
pub fn is_i_pv6(value: String) -> napi::Result<bool> {
    run(move || {
        let out = port::is_i_pv6(value)?;
        Ok(out)
    })
}

/// `IsIri`.
#[napi(js_name = "IsIri")]
pub fn is_iri(value: String) -> napi::Result<bool> {
    run(move || {
        let out = port::is_iri(value)?;
        Ok(out)
    })
}

/// `IsIriReference`.
#[napi(js_name = "IsIriReference")]
pub fn is_iri_reference(value: String) -> napi::Result<bool> {
    run(move || {
        let out = port::is_iri_reference(value)?;
        Ok(out)
    })
}

/// `IsJsonPointer`.
#[napi(js_name = "IsJsonPointer")]
pub fn is_json_pointer(value: String) -> napi::Result<bool> {
    run(move || {
        let out = port::is_json_pointer(value)?;
        Ok(out)
    })
}

/// `IsJsonPointerUriFragment`.
#[napi(js_name = "IsJsonPointerUriFragment")]
pub fn is_json_pointer_uri_fragment(value: String) -> napi::Result<bool> {
    run(move || {
        let out = port::is_json_pointer_uri_fragment(value)?;
        Ok(out)
    })
}

/// `IsRegex`.
#[napi(js_name = "IsRegex")]
pub fn is_regex(value: String) -> napi::Result<bool> {
    run(move || {
        let out = port::is_regex(value)?;
        Ok(out)
    })
}

/// `IsRelativeJsonPointer`.
#[napi(js_name = "IsRelativeJsonPointer")]
pub fn is_relative_json_pointer(value: String) -> napi::Result<bool> {
    run(move || {
        let out = port::is_relative_json_pointer(value)?;
        Ok(out)
    })
}

/// `IsTime`.
#[napi(js_name = "IsTime")]
pub fn is_time(value: String, strict_time_zone: Option<bool>) -> napi::Result<bool> {
    run(move || {
        let out = port::is_time(value, strict_time_zone)?;
        Ok(out)
    })
}

/// `IsUri`.
#[napi(js_name = "IsUri")]
pub fn is_uri(value: String) -> napi::Result<bool> {
    run(move || {
        let out = port::is_uri(value)?;
        Ok(out)
    })
}

/// `IsUriReference`.
#[napi(js_name = "IsUriReference")]
pub fn is_uri_reference(value: String) -> napi::Result<bool> {
    run(move || {
        let out = port::is_uri_reference(value)?;
        Ok(out)
    })
}

/// `IsUriTemplate`.
#[napi(js_name = "IsUriTemplate")]
pub fn is_uri_template(value: String) -> napi::Result<bool> {
    run(move || {
        let out = port::is_uri_template(value)?;
        Ok(out)
    })
}

/// `IsUrl`.
#[napi(js_name = "IsUrl")]
pub fn is_url(value: String) -> napi::Result<bool> {
    run(move || {
        let out = port::is_url(value)?;
        Ok(out)
    })
}

/// `IsUuid`.
#[napi(js_name = "IsUuid")]
pub fn is_uuid(value: String) -> napi::Result<bool> {
    run(move || {
        let out = port::is_uuid(value)?;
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

/// `IsDate` over the binary wire.
#[napi(js_name = "IsDateWire")]
pub fn is_date_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let value: String = r.string16()?;
        let out = &port::is_date(value)?;
        w.bool(*out);
        Ok(())
    })
}

/// `IsDateTime` over the binary wire.
#[napi(js_name = "IsDateTimeWire")]
pub fn is_date_time_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let value: String = r.string16()?;
        let out = &port::is_date_time(value)?;
        w.bool(*out);
        Ok(())
    })
}

/// `IsDuration` over the binary wire.
#[napi(js_name = "IsDurationWire")]
pub fn is_duration_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let value: String = r.string16()?;
        let out = &port::is_duration(value)?;
        w.bool(*out);
        Ok(())
    })
}

/// `IsEmail` over the binary wire.
#[napi(js_name = "IsEmailWire")]
pub fn is_email_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let value: String = r.string16()?;
        let out = &port::is_email(value)?;
        w.bool(*out);
        Ok(())
    })
}

/// `IsHostname` over the binary wire.
#[napi(js_name = "IsHostnameWire")]
pub fn is_hostname_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let value: String = r.string16()?;
        let out = &port::is_hostname(value)?;
        w.bool(*out);
        Ok(())
    })
}

/// `IsIdnEmail` over the binary wire.
#[napi(js_name = "IsIdnEmailWire")]
pub fn is_idn_email_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let value: String = r.string16()?;
        let out = &port::is_idn_email(value)?;
        w.bool(*out);
        Ok(())
    })
}

/// `IsIdnHostname` over the binary wire.
#[napi(js_name = "IsIdnHostnameWire")]
pub fn is_idn_hostname_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let value: String = r.string16()?;
        let out = &port::is_idn_hostname(value)?;
        w.bool(*out);
        Ok(())
    })
}

/// `IsIPv4` over the binary wire.
#[napi(js_name = "IsIPv4Wire")]
pub fn is_i_pv4_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let value: String = r.string16()?;
        let out = &port::is_i_pv4(value)?;
        w.bool(*out);
        Ok(())
    })
}

/// `IsIPv6` over the binary wire.
#[napi(js_name = "IsIPv6Wire")]
pub fn is_i_pv6_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let value: String = r.string16()?;
        let out = &port::is_i_pv6(value)?;
        w.bool(*out);
        Ok(())
    })
}

/// `IsIri` over the binary wire.
#[napi(js_name = "IsIriWire")]
pub fn is_iri_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let value: String = r.string16()?;
        let out = &port::is_iri(value)?;
        w.bool(*out);
        Ok(())
    })
}

/// `IsIriReference` over the binary wire.
#[napi(js_name = "IsIriReferenceWire")]
pub fn is_iri_reference_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let value: String = r.string16()?;
        let out = &port::is_iri_reference(value)?;
        w.bool(*out);
        Ok(())
    })
}

/// `IsJsonPointer` over the binary wire.
#[napi(js_name = "IsJsonPointerWire")]
pub fn is_json_pointer_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let value: String = r.string16()?;
        let out = &port::is_json_pointer(value)?;
        w.bool(*out);
        Ok(())
    })
}

/// `IsJsonPointerUriFragment` over the binary wire.
#[napi(js_name = "IsJsonPointerUriFragmentWire")]
pub fn is_json_pointer_uri_fragment_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let value: String = r.string16()?;
        let out = &port::is_json_pointer_uri_fragment(value)?;
        w.bool(*out);
        Ok(())
    })
}

/// `IsRegex` over the binary wire.
#[napi(js_name = "IsRegexWire")]
pub fn is_regex_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let value: String = r.string16()?;
        let out = &port::is_regex(value)?;
        w.bool(*out);
        Ok(())
    })
}

/// `IsRelativeJsonPointer` over the binary wire.
#[napi(js_name = "IsRelativeJsonPointerWire")]
pub fn is_relative_json_pointer_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let value: String = r.string16()?;
        let out = &port::is_relative_json_pointer(value)?;
        w.bool(*out);
        Ok(())
    })
}

/// `IsTime` over the binary wire.
#[napi(js_name = "IsTimeWire")]
pub fn is_time_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let value: String = r.string16()?;
        let strict_time_zone: Option<bool> = r.opt_js(|r| r.bool())?;
        let out = &port::is_time(value, strict_time_zone)?;
        w.bool(*out);
        Ok(())
    })
}

/// `IsUri` over the binary wire.
#[napi(js_name = "IsUriWire")]
pub fn is_uri_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let value: String = r.string16()?;
        let out = &port::is_uri(value)?;
        w.bool(*out);
        Ok(())
    })
}

/// `IsUriReference` over the binary wire.
#[napi(js_name = "IsUriReferenceWire")]
pub fn is_uri_reference_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let value: String = r.string16()?;
        let out = &port::is_uri_reference(value)?;
        w.bool(*out);
        Ok(())
    })
}

/// `IsUriTemplate` over the binary wire.
#[napi(js_name = "IsUriTemplateWire")]
pub fn is_uri_template_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let value: String = r.string16()?;
        let out = &port::is_uri_template(value)?;
        w.bool(*out);
        Ok(())
    })
}

/// `IsUrl` over the binary wire.
#[napi(js_name = "IsUrlWire")]
pub fn is_url_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let value: String = r.string16()?;
        let out = &port::is_url(value)?;
        w.bool(*out);
        Ok(())
    })
}

/// `IsUuid` over the binary wire.
#[napi(js_name = "IsUuidWire")]
pub fn is_uuid_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let value: String = r.string16()?;
        let out = &port::is_uuid(value)?;
        w.bool(*out);
        Ok(())
    })
}
