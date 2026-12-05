pub mod execute;
pub mod renderer;
pub mod tool;

use std::{path::PathBuf, sync::Arc};

use crate::core::{
    extensions::{ExtensionAPI, ExtensionResult, ToolOptions},
    source_info::BUILTIN_PATH_PREFIX,
    tools::ToolName,
};

use execute::{CodemodeEnv, CodemodeWorkerLimiter};
use tool::{
    AppendEntry, CodemodeMode, CodemodeToolOptions, GuidelinesGetter, NamespaceGetter,
    create_codemode_tool_definition,
};

/// Options of the codemode extension. `models` exposes the model catalog and classifiers to
/// scripts as `models` and defaults to `true`; `limiter` is shared by every session that passes the same one.
#[derive(Clone, Default)]
pub struct CodemodeExtensionOptions {
    pub mode: Option<CodemodeMode>,
    pub inline_budget: Option<usize>,
    pub models: Option<bool>,
    pub limiter: Option<Arc<CodemodeWorkerLimiter>>,
    pub docs_path: Option<String>,
    pub env: Option<CodemodeEnv>,
}

fn read_mode(extension_api: &ExtensionAPI) -> CodemodeMode {
    extension_api
        .get_settings()
        .ok()
        .and_then(|settings| {
            settings
                .get("codemode")
                .and_then(|codemode| codemode.get("mode"))
                .map(|mode| {
                    mode.as_str()
                        .and_then(CodemodeMode::parse)
                        .unwrap_or(CodemodeMode::On)
                })
        })
        .unwrap_or_default()
}

fn read_inline_budget(extension_api: &ExtensionAPI) -> Option<usize> {
    let settings = extension_api.get_settings().ok()?;
    let budget = settings
        .get("codemode")?
        .get("inlineBudget")?
        .as_f64()
        .filter(|budget| budget.is_finite() && *budget >= 0.0)?;
    Some(budget as usize)
}

pub fn create_codemode_extension(
    options: CodemodeExtensionOptions,
) -> impl Fn(ExtensionAPI) -> ExtensionResult<()> {
    move |extension_api: ExtensionAPI| {
        let append_entry: AppendEntry = {
            let extension_api = extension_api.clone();
            Arc::new(move |custom_type, data| {
                let data = serde_json::to_value(data).map_err(|error| error.to_string())?;
                extension_api.append_entry(custom_type, Some(data))
            })
        };
        let get_tool_namespace: NamespaceGetter = {
            let extension_api = extension_api.clone();
            Arc::new(move |name| {
                extension_api
                    .get_all_tools()
                    .ok()?
                    .into_iter()
                    .find(|tool| tool.definition.name() == name)
                    .and_then(|tool| tool.definition.options.namespace.clone())
            })
        };
        let get_tool_guidelines: GuidelinesGetter = {
            let extension_api = extension_api.clone();
            Arc::new(move || {
                extension_api
                    .get_all_tools()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|tool| {
                        (
                            tool.definition.name().to_owned(),
                            tool.definition.options.prompt_guidelines.clone(),
                        )
                    })
                    .collect()
            })
        };
        let mode = options.mode;
        let inline_budget = options.inline_budget;
        let tool_options = CodemodeToolOptions {
            get_tool_namespace: Some(get_tool_namespace),
            get_tool_guidelines: Some(get_tool_guidelines),
            has_builtin_read: Some({
                let extension_api = extension_api.clone();
                let read = ToolName::Read.as_str();
                let source = PathBuf::from(format!("{BUILTIN_PATH_PREFIX}{read}"));
                Arc::new(move || {
                    extension_api.get_all_tools().is_ok_and(|tools| {
                        tools.iter().any(|tool| {
                            tool.definition.name() == read && tool.extension_path == source
                        })
                    })
                })
            }),
            models: options.models.unwrap_or(true),
            append_entry: Some(append_entry),
            get_mode: Some({
                let extension_api = extension_api.clone();
                Arc::new(move || mode.unwrap_or_else(|| read_mode(&extension_api)))
            }),
            get_inline_budget: Some({
                let extension_api = extension_api.clone();
                Arc::new(move || inline_budget.or_else(|| read_inline_budget(&extension_api)))
            }),
            docs_path: options.docs_path.clone(),
            limiter: options.limiter.clone().unwrap_or_default(),
            env: options.env.clone(),
        };
        let mut definition = create_codemode_tool_definition(tool_options);
        definition.options = ToolOptions {
            default_active: Some(false),
            ..definition.options
        };
        extension_api.register_tool(definition)
    }
}
