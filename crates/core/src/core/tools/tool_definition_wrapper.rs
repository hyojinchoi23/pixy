use std::sync::Arc;

use pixy_agent::types::{AgentTool, ToolExecute};
use pixy_ai::types::StreamError;
use tokio_util::sync::CancellationToken;

use crate::core::extensions::types::{ExtensionToolContext, ToolDefinition};

/// Creates the context for one tool call.
pub type ToolContextFactory =
    Arc<dyn Fn(&str, Option<CancellationToken>) -> ExtensionToolContext + Send + Sync>;

fn apply_options(tool: &mut AgentTool, definition: &ToolDefinition) {
    tool.output_schema = definition.options.output_schema.clone();
    tool.execution_mode = definition.options.execution_mode;
    tool.prepare_arguments = definition.options.prepare_arguments.clone();
}

pub fn wrap_tool_definition(definition: &ToolDefinition) -> AgentTool {
    let message = format!("The {} tool has no executor", definition.name());
    let execute: ToolExecute = Arc::new(move |_| {
        let message = message.clone();
        Box::pin(async move { Err(StreamError::new(message)) })
    });
    let mut tool = AgentTool::new(
        (*definition.declaration).clone(),
        definition.label.clone(),
        execute,
    );
    apply_options(&mut tool, definition);
    tool
}

/// Wrap a definition so each call runs its executor with a context made by `ctx_factory`.
pub fn wrap_tool_definition_with_context(
    definition: &ToolDefinition,
    ctx_factory: ToolContextFactory,
) -> AgentTool {
    let run = definition.execute.clone();
    let execute: ToolExecute = Arc::new(move |execution| {
        let run = run.clone();
        let ctx = ctx_factory(&execution.tool_call_id, execution.signal.clone());
        Box::pin(async move { run((execution, ctx)).await.map_err(StreamError::new) })
    });
    let mut tool = AgentTool::new(
        (*definition.declaration).clone(),
        definition.label.clone(),
        execute,
    );
    apply_options(&mut tool, definition);
    tool
}

pub fn wrap_tool_definitions(definitions: &[ToolDefinition]) -> Vec<AgentTool> {
    definitions.iter().map(wrap_tool_definition).collect()
}

pub fn wrap_tool_definitions_with_context(
    definitions: &[ToolDefinition],
    ctx_factory: &ToolContextFactory,
) -> Vec<AgentTool> {
    definitions
        .iter()
        .map(|definition| wrap_tool_definition_with_context(definition, ctx_factory.clone()))
        .collect()
}
