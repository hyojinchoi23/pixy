pub mod ask;
pub mod codemode;
pub mod llama;
pub mod mcp;
pub mod tool_search;

use std::sync::Arc;

use crate::core::extensions::{ExtensionAPI, ExtensionResult};

pub type ExtensionFactory = Arc<dyn Fn(ExtensionAPI) -> ExtensionResult<()> + Send + Sync>;

#[derive(Clone)]
pub struct InlineExtension {
    pub name: &'static str,
    pub factory: ExtensionFactory,
    pub replaceable: bool,
    pub builtin: bool,
}

/// The built-in extensions of this package that are ported so far: `llama.cpp`, `codemode`, `tool-search`, and `mcp`.
/// An extension that registers `codemode`, `tool_search`, or `/mcp` takes over instead of running alongside.
/// `codemode` takes its worker slots from `limiter` and points the model at the installed `docs_path`. The host owns
/// the limiter, so every session and every reload of one process shares the same worker limit (ADR-029); there is no
/// default factory that would create a limiter per call.
pub fn built_in_extensions_with(
    limiter: Arc<codemode::execute::CodemodeWorkerLimiter>,
    docs_path: Option<String>,
) -> Vec<InlineExtension> {
    built_in_extensions_with_http(limiter, docs_path, Ok(Default::default()))
}

pub fn built_in_extensions_with_http(
    limiter: Arc<codemode::execute::CodemodeWorkerLimiter>,
    docs_path: Option<String>,
    http: Result<pixy_ai::utils::http::HttpConfig, pixy_ai::types::StreamError>,
) -> Vec<InlineExtension> {
    vec![
        InlineExtension {
            name: "llama.cpp",
            factory: Arc::new(llama::create_llama_extension(
                llama::LlamaExtensionOptions {
                    http: Some(http),
                    ..Default::default()
                },
            )),
            replaceable: false,
            builtin: true,
        },
        InlineExtension {
            name: "codemode",
            factory: Arc::new(codemode::create_codemode_extension(
                codemode::CodemodeExtensionOptions {
                    limiter: Some(limiter),
                    docs_path,
                    ..Default::default()
                },
            )),
            replaceable: true,
            builtin: true,
        },
        InlineExtension {
            name: "tool-search",
            factory: Arc::new(tool_search::create_tool_search_extension()),
            replaceable: true,
            builtin: true,
        },
        InlineExtension {
            name: "ask",
            factory: Arc::new(ask::create_ask_extension()),
            replaceable: true,
            builtin: true,
        },
        InlineExtension {
            name: "mcp",
            factory: Arc::new(mcp::create_mcp_extension(Default::default())),
            replaceable: true,
            builtin: true,
        },
    ]
}
