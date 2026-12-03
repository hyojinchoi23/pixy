//! Cloudflare Workers entry of the original. It builds on a Wrangler-compiled QuickJS wasm
//! module and Durable Objects, which the native Rust port does not have: every operation here
//! reports [`CodemodeUnsupported`].

use crate::runtime::inline::InlineCodemodeSandbox;
use crate::runtime::remote::{CodemodeRemoteExchange, CodemodeRemoteRequest};
use crate::types::CodemodeSandboxBaseOptions;
use crate::wasm::{CodemodeUnsupported, CodemodeWasmModule};

const UNSUPPORTED: &str = "The Cloudflare entry needs Workers and a Wrangler-compiled QuickJS wasm module; the Rust port runs QuickJS natively";

/// Default VM memory limit of [`CodemodeSandboxDurableObject`]. Isolates have 128 MB in total.
pub const DEFAULT_REMOTE_MEMORY_LIMIT_BYTES: usize = 32 * 1024 * 1024;

/// `quickjs-wasi/quickjs.wasm`, compiled by Wrangler.
pub fn cloudflare_quickjs_wasm() -> Result<CodemodeWasmModule, CodemodeUnsupported> {
    Err(CodemodeUnsupported::new(UNSUPPORTED))
}

/// `InlineCodemodeSandbox` with the QuickJS module Wrangler bundled.
pub fn create_inline_codemode_sandbox(
    _options: CodemodeSandboxBaseOptions,
) -> Result<InlineCodemodeSandbox, CodemodeUnsupported> {
    Err(CodemodeUnsupported::new(UNSUPPORTED))
}

/// The remote end of `RemoteCodemodeSandbox` as a Durable Object.
#[derive(Clone, Debug)]
pub struct CodemodeSandboxDurableObject {
    /// Interrupt polls per execution; the client may only ask for less.
    pub max_interrupt_budget: u64,
    /// VM memory per execution; the client may only ask for less.
    pub max_memory_limit_bytes: usize,
}

impl Default for CodemodeSandboxDurableObject {
    fn default() -> Self {
        Self {
            max_interrupt_budget: crate::runtime::inline::DEFAULT_INTERRUPT_BUDGET,
            max_memory_limit_bytes: DEFAULT_REMOTE_MEMORY_LIMIT_BYTES,
        }
    }
}

impl CodemodeSandboxDurableObject {
    pub async fn execute(
        &self,
        _request: CodemodeRemoteRequest,
        _exchange: CodemodeRemoteExchange,
    ) -> Result<(), CodemodeUnsupported> {
        Err(CodemodeUnsupported::new(UNSUPPORTED))
    }
}
