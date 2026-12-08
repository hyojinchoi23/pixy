mod tool;

use crate::core::extensions::{ExtensionAPI, ExtensionResult};

pub fn create_ask_extension() -> impl Fn(ExtensionAPI) -> ExtensionResult<()> {
    |api| api.register_tool(tool::create_ask_tool_definition())
}
