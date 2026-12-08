//! Rust port of `packages/codemode`: sandboxed JavaScript execution where the only capability is
//! calling injected tools. The VM is QuickJS (`rquickjs`, ADR-016), created per execution
//! (ADR-026, ADR-029).

pub mod cloudflare;
pub mod declarations;
pub mod identifier;
mod js_text;
pub mod portable;
pub mod runtime;
pub mod source;
pub mod types;
pub mod wasm;

pub use declarations::{
    DEFAULT_INPUT_SCHEMA_MAX_CHARS, RenderDeclarationsOptions, RenderSignatureOptions,
    SchemaToTypeOptions, ToolView, canonical_schema_ref, render_declarations,
    render_tool_output_type, render_tool_sample, render_tool_signature, resolve_schema_ref,
    schema_to_type, tool_view,
};
pub use identifier::to_codemode_identifier;
pub use runtime::engine::{EngineError, ScriptEvaluator};
pub use runtime::execution::{CodemodeRun, CodemodeSandboxBase, CodemodeUsageError};
pub use runtime::host::CodemodeSandbox;
pub use runtime::inline::{
    DEFAULT_INTERRUPT_BUDGET, InlineCodemodeSandbox, InlineCodemodeSandboxOptions,
};
pub use runtime::prelude_source::{
    MAX_OUTPUT_CHARS, MAX_OUTPUT_ITEMS, MAX_STORE_TOTAL_CHARS, MAX_STORE_VALUE_CHARS,
};
pub use runtime::remote::{
    CodemodeRemote, CodemodeRemoteExchange, CodemodeRemoteMessage, CodemodeRemoteReply,
    CodemodeRemoteRequest, CodemodeServeOptions, RemoteCodemodeSandbox,
    RemoteCodemodeSandboxOptions, serve_codemode_remote,
};
pub use runtime::repl::CodemodeRepl;
pub use source::{
    CODEMODE_OPTIONS_PREFIX, CODEMODE_SOURCE_GRAMMAR, CodemodeSourceError, CodemodeSourceOptions,
    ParsedCodemodeSource, parse_codemode_source,
};
pub use types::*;
pub use wasm::{CodemodeUnsupported, CodemodeWasmModule, load_quickjs_wasm};
