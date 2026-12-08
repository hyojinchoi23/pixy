//! JS bindings for `packages/tui/src/utils.ts`: generated from the signatures in `port.rs` by rust-anything.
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

/// `visibleWidth`.
#[napi(js_name = "visibleWidth")]
pub fn visible_width(str: String) -> napi::Result<f64> {
    run(move || {
        let out = port::visible_width(str)?;
        Ok(out)
    })
}

/// `stripTerminalSequences`.
#[napi(js_name = "stripTerminalSequences")]
pub fn strip_terminal_sequences(str: String) -> napi::Result<String> {
    run(move || {
        let out = port::strip_terminal_sequences(str)?;
        Ok(out)
    })
}

/// `replaceControlCharacters`.
#[napi(js_name = "replaceControlCharacters")]
pub fn replace_control_characters(str: String) -> napi::Result<String> {
    run(move || {
        let out = port::replace_control_characters(str)?;
        Ok(out)
    })
}

/// `getGraphemeCellRange`.
#[napi(js_name = "getGraphemeCellRange")]
pub fn get_grapheme_cell_range(line: String, column: f64) -> napi::Result<String> {
    run(move || {
        let out = port::get_grapheme_cell_range(line, column)?;
        crate::js::to_json(&out)
    })
}

/// `getOsc8LinkAtColumn`.
#[napi(js_name = "getOsc8LinkAtColumn")]
pub fn get_osc8_link_at_column(
    line: String,
    column: f64,
) -> napi::Result<napi::bindgen_prelude::Either<String, ()>> {
    run(move || {
        let out = port::get_osc8_link_at_column(line, column)?;
        Ok(out.map_or(
            napi::bindgen_prelude::Either::B(()),
            napi::bindgen_prelude::Either::A,
        ))
    })
}

/// `normalizeTerminalOutput`.
#[napi(js_name = "normalizeTerminalOutput")]
pub fn normalize_terminal_output(str: String) -> napi::Result<String> {
    run(move || {
        let out = port::normalize_terminal_output(str)?;
        Ok(out)
    })
}

/// `extractAnsiCode`.
#[napi(js_name = "extractAnsiCode")]
pub fn extract_ansi_code(str: String, pos: f64) -> napi::Result<String> {
    run(move || {
        let out = port::extract_ansi_code(str, pos)?;
        crate::js::to_json(&out)
    })
}

/// `getActiveBackgroundAnsi`.
#[napi(js_name = "getActiveBackgroundAnsi")]
pub fn get_active_background_ansi(text: String) -> napi::Result<String> {
    run(move || {
        let out = port::get_active_background_ansi(text)?;
        Ok(out)
    })
}

/// `wrapTextWithAnsi`.
#[napi(js_name = "wrapTextWithAnsi")]
pub fn wrap_text_with_ansi(text: String, width: f64) -> napi::Result<Vec<String>> {
    run(move || {
        let out = port::wrap_text_with_ansi(text, width)?;
        Ok(out)
    })
}

/// `isWhitespaceChar`.
#[napi(js_name = "isWhitespaceChar")]
pub fn is_whitespace_char(char: String) -> napi::Result<bool> {
    run(move || {
        let out = port::is_whitespace_char(char)?;
        Ok(out)
    })
}

/// `isPunctuationChar`.
#[napi(js_name = "isPunctuationChar")]
pub fn is_punctuation_char(char: String) -> napi::Result<bool> {
    run(move || {
        let out = port::is_punctuation_char(char)?;
        Ok(out)
    })
}

/// `truncateToWidth`.
#[napi(js_name = "truncateToWidth")]
pub fn truncate_to_width(
    text: String,
    max_width: f64,
    ellipsis: Option<String>,
    pad: Option<bool>,
) -> napi::Result<String> {
    run(move || {
        let out = port::truncate_to_width(text, max_width, ellipsis, pad)?;
        Ok(out)
    })
}

/// `sliceByColumn`.
#[napi(js_name = "sliceByColumn")]
pub fn slice_by_column(
    line: String,
    start_col: f64,
    length: f64,
    strict: Option<bool>,
) -> napi::Result<String> {
    run(move || {
        let out = port::slice_by_column(line, start_col, length, strict)?;
        Ok(out)
    })
}

/// `sliceWithWidth`.
#[napi(js_name = "sliceWithWidth")]
pub fn slice_with_width(
    line: String,
    start_col: f64,
    length: f64,
    strict: Option<bool>,
) -> napi::Result<String> {
    run(move || {
        let out = port::slice_with_width(line, start_col, length, strict)?;
        crate::js::to_json(&out)
    })
}

/// `extractSegments`.
#[napi(js_name = "extractSegments")]
pub fn extract_segments(
    line: String,
    before_end: f64,
    after_start: f64,
    after_len: f64,
    strict_after: Option<bool>,
) -> napi::Result<String> {
    run(move || {
        let out = port::extract_segments(line, before_end, after_start, after_len, strict_after)?;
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

/// `visibleWidth` over the binary wire.
#[napi(js_name = "visibleWidthWire")]
pub fn visible_width_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let str: String = r.string16()?;
        let out = &port::visible_width(str)?;
        w.f64(*out);
        Ok(())
    })
}

/// `stripTerminalSequences` over the binary wire.
#[napi(js_name = "stripTerminalSequencesWire")]
pub fn strip_terminal_sequences_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let str: String = r.string16()?;
        let out = &port::strip_terminal_sequences(str)?;
        w.string16(out);
        Ok(())
    })
}

/// `replaceControlCharacters` over the binary wire.
#[napi(js_name = "replaceControlCharactersWire")]
pub fn replace_control_characters_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let str: String = r.string16()?;
        let out = &port::replace_control_characters(str)?;
        w.string16(out);
        Ok(())
    })
}

static S_GET_GRAPHEME_CELL_RANGE_OUT: wire::Schema = wire::Schema::OptJs(&wire::Schema::Obj(&[
    ("start", wire::Schema::Num),
    ("end", wire::Schema::Num),
]));

/// `getGraphemeCellRange` over the binary wire.
#[napi(js_name = "getGraphemeCellRangeWire")]
pub fn get_grapheme_cell_range_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let line: String = r.string16()?;
        let column: f64 = r.f64()?;
        let out = &port::get_grapheme_cell_range(line, column)?;
        match out {
            Some(x0) => {
                w.tag(1);
                wire::write_value(w, x0, S_GET_GRAPHEME_CELL_RANGE_OUT.inner())?;
            }
            None => w.tag(0),
        }
        Ok(())
    })
}

/// `getOsc8LinkAtColumn` over the binary wire.
#[napi(js_name = "getOsc8LinkAtColumnWire")]
pub fn get_osc8_link_at_column_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let line: String = r.string16()?;
        let column: f64 = r.f64()?;
        let out = &port::get_osc8_link_at_column(line, column)?;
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

/// `normalizeTerminalOutput` over the binary wire.
#[napi(js_name = "normalizeTerminalOutputWire")]
pub fn normalize_terminal_output_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let str: String = r.string16()?;
        let out = &port::normalize_terminal_output(str)?;
        w.string16(out);
        Ok(())
    })
}

static S_EXTRACT_ANSI_CODE_OUT: wire::Schema = wire::Schema::OptJs(&wire::Schema::Obj(&[
    ("code", wire::Schema::Str16),
    ("length", wire::Schema::Num),
]));

/// `extractAnsiCode` over the binary wire.
#[napi(js_name = "extractAnsiCodeWire")]
pub fn extract_ansi_code_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let str: String = r.string16()?;
        let pos: f64 = r.f64()?;
        let out = &port::extract_ansi_code(str, pos)?;
        match out {
            Some(x0) => {
                w.tag(1);
                wire::write_value(w, x0, S_EXTRACT_ANSI_CODE_OUT.inner())?;
            }
            None => w.tag(2),
        }
        Ok(())
    })
}

/// `getActiveBackgroundAnsi` over the binary wire.
#[napi(js_name = "getActiveBackgroundAnsiWire")]
pub fn get_active_background_ansi_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let text: String = r.string16()?;
        let out = &port::get_active_background_ansi(text)?;
        w.string16(out);
        Ok(())
    })
}

/// `wrapTextWithAnsi` over the binary wire.
#[napi(js_name = "wrapTextWithAnsiWire")]
pub fn wrap_text_with_ansi_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let text: String = r.string16()?;
        let width: f64 = r.f64()?;
        let out = &port::wrap_text_with_ansi(text, width)?;
        w.tag(1);
        w.count(out.len());
        for x0 in out.iter() {
            w.string16(x0);
        }
        Ok(())
    })
}

/// `isWhitespaceChar` over the binary wire.
#[napi(js_name = "isWhitespaceCharWire")]
pub fn is_whitespace_char_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let char: String = r.string16()?;
        let out = &port::is_whitespace_char(char)?;
        w.bool(*out);
        Ok(())
    })
}

/// `isPunctuationChar` over the binary wire.
#[napi(js_name = "isPunctuationCharWire")]
pub fn is_punctuation_char_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let char: String = r.string16()?;
        let out = &port::is_punctuation_char(char)?;
        w.bool(*out);
        Ok(())
    })
}

/// `truncateToWidth` over the binary wire.
#[napi(js_name = "truncateToWidthWire")]
pub fn truncate_to_width_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let text: String = r.string16()?;
        let max_width: f64 = r.f64()?;
        let ellipsis: Option<String> = r.opt_js(|r| r.string16())?;
        let pad: Option<bool> = r.opt_js(|r| r.bool())?;
        let out = &port::truncate_to_width(text, max_width, ellipsis, pad)?;
        w.string16(out);
        Ok(())
    })
}

/// `sliceByColumn` over the binary wire.
#[napi(js_name = "sliceByColumnWire")]
pub fn slice_by_column_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let line: String = r.string16()?;
        let start_col: f64 = r.f64()?;
        let length: f64 = r.f64()?;
        let strict: Option<bool> = r.opt_js(|r| r.bool())?;
        let out = &port::slice_by_column(line, start_col, length, strict)?;
        w.string16(out);
        Ok(())
    })
}

static S_SLICE_WITH_WIDTH_OUT: wire::Schema =
    wire::Schema::Obj(&[("text", wire::Schema::Str16), ("width", wire::Schema::Num)]);

/// `sliceWithWidth` over the binary wire.
#[napi(js_name = "sliceWithWidthWire")]
pub fn slice_with_width_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let line: String = r.string16()?;
        let start_col: f64 = r.f64()?;
        let length: f64 = r.f64()?;
        let strict: Option<bool> = r.opt_js(|r| r.bool())?;
        let out = &port::slice_with_width(line, start_col, length, strict)?;
        wire::write_value(w, out, &S_SLICE_WITH_WIDTH_OUT)?;
        Ok(())
    })
}

static S_EXTRACT_SEGMENTS_OUT: wire::Schema = wire::Schema::Obj(&[
    ("before", wire::Schema::Str16),
    ("beforeWidth", wire::Schema::Num),
    ("after", wire::Schema::Str16),
    ("afterWidth", wire::Schema::Num),
]);

/// `extractSegments` over the binary wire.
#[napi(js_name = "extractSegmentsWire")]
pub fn extract_segments_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let line: String = r.string16()?;
        let before_end: f64 = r.f64()?;
        let after_start: f64 = r.f64()?;
        let after_len: f64 = r.f64()?;
        let strict_after: Option<bool> = r.opt_js(|r| r.bool())?;
        let out = &port::extract_segments(line, before_end, after_start, after_len, strict_after)?;
        wire::write_value(w, out, &S_EXTRACT_SEGMENTS_OUT)?;
        Ok(())
    })
}
