//! Sandboxes that need no thread of the host's own: `InlineCodemodeSandbox` runs the VM with an
//! interrupt budget and `RemoteCodemodeSandbox` runs it in another isolate. This entry mirrors
//! the original `portable` module, which works in Cloudflare Workers, Durable Objects, and browsers.

pub use crate::identifier::to_codemode_identifier;
pub use crate::runtime::execution::CodemodeSandboxBase;
pub use crate::runtime::inline::{
    DEFAULT_INTERRUPT_BUDGET, InlineCodemodeSandbox, InlineCodemodeSandboxOptions,
};
pub use crate::runtime::prelude_source::{
    MAX_OUTPUT_CHARS, MAX_OUTPUT_ITEMS, MAX_STORE_TOTAL_CHARS, MAX_STORE_VALUE_CHARS,
};
pub use crate::runtime::protocol::{HostToWorkerMessage, VmStartData, WorkerToHostMessage};
pub use crate::runtime::remote::{
    CodemodeRemote, CodemodeRemoteExchange, CodemodeRemoteMessage, CodemodeRemoteReply,
    CodemodeRemoteRequest, CodemodeServeOptions, RemoteCodemodeSandbox,
    RemoteCodemodeSandboxOptions, serve_codemode_remote,
};
pub use crate::types::*;
pub use crate::wasm::CodemodeWasmModule;
