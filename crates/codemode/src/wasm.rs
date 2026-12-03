use std::fmt;
use std::path::Path;

/// A compiled `WebAssembly.Module` of `quickjs-wasi/quickjs.wasm` in the original. The Rust port
/// links QuickJS natively (`rquickjs`, ADR-016), so no value of this type exists.
#[derive(Debug, Clone, Copy)]
pub enum CodemodeWasmModule {}

/// The operation belongs to another execution environment than the native Rust port.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodemodeUnsupported {
    pub message: String,
}

impl CodemodeUnsupported {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for CodemodeUnsupported {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for CodemodeUnsupported {}

/// Read and compile the QuickJS wasm once per path. Not supported: QuickJS is linked natively, so
/// there is no wasm file to load.
pub fn load_quickjs_wasm(_path: Option<&Path>) -> Result<CodemodeWasmModule, CodemodeUnsupported> {
    Err(CodemodeUnsupported::new(
        "QuickJS is linked natively through rquickjs, so there is no wasm module to load",
    ))
}
