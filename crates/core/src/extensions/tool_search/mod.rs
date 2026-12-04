pub mod tool;

use std::sync::Arc;

use crate::core::extensions::{ExtensionAPI, ExtensionResult, ToolOptions};

use tool::{ToolSearchToolOptions, ToolSearchTools, create_tool_search_tool_definition};

pub fn create_tool_search_extension() -> impl Fn(ExtensionAPI) -> ExtensionResult<()> {
    |extension_api: ExtensionAPI| {
        let mut definition = create_tool_search_tool_definition(ToolSearchToolOptions {
            tools: Some(Arc::new(extension_api.clone()) as Arc<dyn ToolSearchTools>),
        });
        definition.options = ToolOptions {
            default_active: Some(false),
            ..definition.options
        };
        extension_api.register_tool(definition)
    }
}
