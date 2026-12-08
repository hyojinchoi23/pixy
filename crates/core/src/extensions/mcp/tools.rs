use std::sync::Arc;

use futures::{FutureExt, future::BoxFuture};
use pixy_agent::types::{AgentToolResult, ToolExecution};
use pixy_ai::types::{ImageContent, InputContent, TextContent, Tool};
use pixy_mcp::{
    abort::{AbortController, AbortSignal},
    client::McpRequestOptions,
    input_schema::normalize_mcp_input_schema,
    model_content::{McpModelContentOptions, to_mcp_model_content},
    output_limit::{McpOutputSaver, SaveData, limit_mcp_content},
    protocol::{content::CallToolResult, content::LlmContent, jsonrpc::McpFailure},
    result_schema::create_mcp_result_schema,
};
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use super::config::McpExposure;
use crate::{
    core::{
        extensions::{
            ExtensionToolContext, McpToolIdentity, ToolAnnotations, ToolDefinition, ToolExposure,
            ToolNamespace, ToolOptions,
        },
        mcp_servers::READ_MCP_RESOURCE_TOOL,
        session_environment::SessionEnvironment,
    },
    utils::{
        output_files::write_output_file,
        platform::{HostPlatform, temp_dir},
    },
};

pub fn to_tool_exposure(exposure: McpExposure) -> ToolExposure {
    crate::core::agent_session::tool_loadout::mcp_tool_exposure(exposure)
}

#[derive(Clone, Debug, PartialEq)]
pub struct McpToolDetails {
    pub server: String,
    pub tool: String,
    pub full_output_path: Option<String>,
}

impl McpToolDetails {
    pub fn to_value(&self) -> Value {
        let mut details = json!({ "server": self.server, "tool": self.tool });
        if let Some(path) = &self.full_output_path {
            details["fullOutputPath"] = Value::String(path.clone());
        }
        details
    }

    pub fn from_value(value: &Value) -> Option<Self> {
        Some(Self {
            server: value.get("server")?.as_str()?.to_owned(),
            tool: value.get("tool")?.as_str()?.to_owned(),
            full_output_path: value
                .get("fullOutputPath")
                .and_then(Value::as_str)
                .map(str::to_owned),
        })
    }
}

pub fn temp_saver(temp_dir: std::path::PathBuf) -> McpOutputSaver {
    Arc::new(move |data, extension| {
        let temp_dir = temp_dir.clone();
        async move {
            let bytes = match data {
                SaveData::Text(text) => text.into_bytes(),
                SaveData::Bytes(bytes) => bytes,
            };
            write_output_file(
                &temp_dir,
                pixy_identity::TEMP_MCP_PREFIX,
                &extension,
                &bytes,
            )
            .await
            .map(|path| path.display().to_string())
            .map_err(|error| error.to_string())
        }
        .boxed()
    })
}

pub fn default_saver(environment: &SessionEnvironment) -> McpOutputSaver {
    temp_saver(temp_dir(HostPlatform::current(), environment))
}

pub trait McpToolCaller: Send + Sync {
    fn call_tool(
        &self,
        name: String,
        args: Map<String, Value>,
        options: McpRequestOptions,
    ) -> BoxFuture<'static, Result<CallToolResult, McpFailure>>;
}

pub type GetMcpClient =
    Arc<dyn Fn() -> BoxFuture<'static, Result<Arc<dyn McpToolCaller>, String>> + Send + Sync>;

pub fn content_to_input(content: Vec<LlmContent>) -> Vec<InputContent> {
    content
        .into_iter()
        .map(|block| match block {
            LlmContent::Text { text } => InputContent::Text(TextContent {
                text,
                text_signature: None,
            }),
            LlmContent::Image { data, mime_type } => {
                InputContent::Image(ImageContent { data, mime_type })
            }
        })
        .collect()
}

fn text_of(content: &[LlmContent]) -> String {
    content
        .iter()
        .filter_map(|block| match block {
            LlmContent::Text { text } => Some(text.as_str()),
            LlmContent::Image { .. } => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Clone)]
pub struct ConvertMcpResultOptions {
    pub save_output: McpOutputSaver,
    pub readable_resources: bool,
}

pub async fn convert_mcp_result(
    server: &str,
    tool: &str,
    result: &CallToolResult,
    options: ConvertMcpResultOptions,
) -> AgentToolResult {
    let save_output = options.save_output;
    let mut converted = to_mcp_model_content(
        server,
        result,
        &McpModelContentOptions {
            save_output: Some(save_output.clone()),
            read_resource_tool: options
                .readable_resources
                .then(|| READ_MCP_RESOURCE_TOOL.to_owned()),
        },
    )
    .await;
    if result.is_error == Some(true) && text_of(&converted).is_empty() {
        converted.push(LlmContent::text(format!(
            "MCP tool {server}/{tool} returned an error"
        )));
    }
    let limited = limit_mcp_content(converted, Some(&save_output)).await;
    let mut script_result =
        serde_json::to_value(result).expect("INFALLIBLE: call tool results hold only JSON values");
    if let Value::Object(map) = &mut script_result {
        map.remove("_meta");
    }
    AgentToolResult {
        content: Some(content_to_input(limited.content)),
        details: Some(
            McpToolDetails {
                server: server.to_owned(),
                tool: tool.to_owned(),
                full_output_path: limited.full_output_path,
            }
            .to_value(),
        ),
        structured_content: Some(script_result),
        is_error: (result.is_error == Some(true)).then_some(true),
        ..AgentToolResult::default()
    }
}

pub struct McpAbort {
    controller: AbortController,
    watcher: Option<tokio::task::JoinHandle<()>>,
}

impl McpAbort {
    pub fn new(token: Option<CancellationToken>) -> Self {
        let controller = AbortController::new();
        let watcher = token.map(|token| {
            if token.is_cancelled() {
                controller.abort();
            }
            let controller = controller.clone();
            tokio::spawn(async move {
                token.cancelled().await;
                controller.abort();
            })
        });
        Self {
            controller,
            watcher,
        }
    }

    pub fn signal(&self) -> AbortSignal {
        self.controller.signal()
    }
}

impl Drop for McpAbort {
    fn drop(&mut self) {
        if let Some(watcher) = self.watcher.take() {
            watcher.abort();
        }
    }
}

const ANNOTATION_HINTS: [&str; 4] = [
    "readOnlyHint",
    "destructiveHint",
    "idempotentHint",
    "openWorldHint",
];

fn to_tool_annotations(tool: &pixy_mcp::protocol::types::Tool) -> Option<ToolAnnotations> {
    let annotations = tool.annotations.as_ref()?;
    let value = serde_json::to_value(annotations).ok()?;
    let hint = |name: &str| value.get(name).and_then(Value::as_bool);
    let result = ToolAnnotations {
        read_only_hint: hint(ANNOTATION_HINTS[0]),
        destructive_hint: hint(ANNOTATION_HINTS[1]),
        idempotent_hint: hint(ANNOTATION_HINTS[2]),
        open_world_hint: hint(ANNOTATION_HINTS[3]),
    };
    (result.read_only_hint.is_some()
        || result.destructive_hint.is_some()
        || result.idempotent_hint.is_some()
        || result.open_world_hint.is_some())
    .then_some(result)
}

pub fn js_number(value: f64) -> String {
    ryu_js::Buffer::new().format(value).to_owned()
}

pub struct McpToolDefinitionOptions {
    pub server: String,
    pub tool: pixy_mcp::protocol::types::Tool,
    pub name: String,
    pub exposure: McpExposure,
    pub namespace: ToolNamespace,
    pub timeout_ms: u64,
    pub get_client: GetMcpClient,
    pub readable_resources: Arc<dyn Fn() -> bool + Send + Sync>,
}

pub(crate) struct McpRegistration(McpToolIdentity);

impl McpRegistration {
    pub(super) fn resource(server_argument: &'static str) -> Self {
        Self(McpToolIdentity::Resource { server_argument })
    }

    pub(crate) fn into_identity(self) -> McpToolIdentity {
        self.0
    }
}

pub fn create_mcp_tool_definition(options: McpToolDefinitionOptions) -> ToolDefinition {
    let McpToolDefinitionOptions {
        server,
        tool,
        name,
        exposure,
        namespace,
        timeout_ms,
        get_client,
        readable_resources,
    } = options;
    let title = tool
        .title
        .clone()
        .or_else(|| tool.annotations.as_ref().and_then(|a| a.title.clone()));
    let annotations = to_tool_annotations(&tool);
    let label = format!("{server}/{}", tool.name);
    let description = tool
        .description
        .as_deref()
        .map(|description| crate::utils::text::trim_js(description).to_owned())
        .filter(|description| !description.is_empty())
        .or(title)
        .unwrap_or_else(|| format!("MCP tool {} from server {server}", tool.name));
    let parameters = Value::Object(normalize_mcp_input_schema(&tool.input_schema));
    let output_schema = Value::Object(create_mcp_result_schema(tool.output_schema.as_ref()));
    let tool_name = tool.name.clone();
    let execute_server = server.clone();
    let execute: crate::core::extensions::ExtensionToolExecute = Arc::new(
        move |(execution, context): (ToolExecution, ExtensionToolContext)| {
            let get_client = get_client.clone();
            let readable_resources = readable_resources.clone();
            let server = execute_server.clone();
            let tool_name = tool_name.clone();
            async move {
                let client = get_client().await?;
                let save_output = default_saver(
                    &context
                        .session
                        .environment()
                        .map_err(|error| error.to_string())?,
                );
                let args = match &execution.args {
                    Value::Object(args) => args.clone(),
                    _ => Map::new(),
                };
                let abort = McpAbort::new(execution.signal.clone());
                let on_update = execution.on_update.clone();
                let progress_server = server.clone();
                let progress_tool = tool_name.clone();
                let on_progress: pixy_mcp::client::ProgressCallback = Arc::new(move |progress| {
                    let total = progress
                        .total
                        .map(|total| format!("/{}", js_number(total)))
                        .unwrap_or_default();
                    let text = progress.message.clone().unwrap_or_else(|| {
                        format!("Progress {}{total}", js_number(progress.progress))
                    });
                    on_update(AgentToolResult {
                        content: Some(vec![InputContent::Text(TextContent {
                            text,
                            text_signature: None,
                        })]),
                        details: Some(
                            McpToolDetails {
                                server: progress_server.clone(),
                                tool: progress_tool.clone(),
                                full_output_path: None,
                            }
                            .to_value(),
                        ),
                        ..AgentToolResult::default()
                    });
                });
                let result = client
                    .call_tool(
                        tool_name.clone(),
                        args,
                        McpRequestOptions {
                            signal: Some(abort.signal()),
                            timeout_ms: Some(timeout_ms),
                            on_progress: Some(on_progress),
                            on_extension_result: None,
                        },
                    )
                    .await
                    .map_err(|error| error.message())?;
                Ok(convert_mcp_result(
                    &server,
                    &tool_name,
                    &result,
                    ConvertMcpResultOptions {
                        save_output,
                        readable_resources: readable_resources(),
                    },
                )
                .await)
            }
            .boxed()
        },
    );
    let mut definition = ToolDefinition::new_mcp(
        Tool {
            name: name.clone(),
            description,
            parameters,
            constrained_sampling: None,
        },
        label,
        execute,
        McpRegistration(McpToolIdentity::Tool {
            server,
            tool: tool.name,
        }),
    );
    definition.options = ToolOptions {
        output_schema: Some(output_schema),
        exposure: to_tool_exposure(exposure),
        inline_in_direct_codemode: exposure == McpExposure::Codemode,
        namespace: Some(namespace),
        annotations,
        ..ToolOptions::default()
    };
    definition
}

#[cfg(test)]
pub(crate) fn mcp_test_tool_definition(
    server: &str,
    remote_name: &str,
    exposure: McpExposure,
    declaration: Tool,
) -> ToolDefinition {
    create_mcp_tool_definition(McpToolDefinitionOptions {
        server: server.to_owned(),
        tool: serde_json::from_value(json!({
            "name": remote_name,
            "description": declaration.description,
            "inputSchema": declaration.parameters,
        }))
        .unwrap(),
        name: declaration.name,
        exposure,
        namespace: ToolNamespace {
            name: pixy_mcp::naming::mcp_namespace(server),
            aliases: Vec::new(),
            description: None,
            instructions: None,
        },
        timeout_ms: 1_000,
        get_client: Arc::new(|| Box::pin(async { unreachable!() })),
        readable_resources: Arc::new(|| false),
    })
}
