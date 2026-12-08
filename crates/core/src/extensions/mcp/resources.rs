use std::sync::Arc;

use futures::{FutureExt, future::BoxFuture};
use pixy_agent::types::{AgentToolResult, ToolExecution};
use pixy_ai::types::Tool;
use pixy_mcp::{
    client::McpRequestOptions,
    model_content::{McpModelContentOptions, to_mcp_model_content},
    output_limit::{McpOutputSaver, limit_mcp_content},
    protocol::{
        content::{
            CallToolResult, ContentBlock, EmbeddedResource, EmbeddedResourceContent, LlmContent,
        },
        jsonrpc::McpFailure,
        types::{
            ListResourceTemplatesResult, ListResourcesResult, ReadResourceResult, Resource,
            ResourceContents, ResourceTemplate,
        },
    },
};
use serde_json::{Map, Value, json};

use super::{
    config::McpExposure,
    tools::{McpAbort, McpRegistration, McpToolDetails, content_to_input, to_tool_exposure},
};
use crate::core::extensions::{
    ExtensionToolContext, ExtensionToolExecute, ToolAnnotations, ToolDefinition, ToolOptions,
};
pub use crate::core::mcp_servers::{
    LIST_MCP_RESOURCE_TEMPLATES_TOOL, LIST_MCP_RESOURCES_TOOL, READ_MCP_RESOURCE_TOOL,
};

const SERVER_ARGUMENT: &str = "server";

pub trait McpResourceServer: Send + Sync {
    fn name(&self) -> String;
    fn timeout_ms(&self) -> u64;
    fn resources_page(
        &self,
        cursor: Option<String>,
        options: McpRequestOptions,
    ) -> BoxFuture<'static, Result<ListResourcesResult, McpFailure>>;
    fn resource_templates_page(
        &self,
        cursor: Option<String>,
        options: McpRequestOptions,
    ) -> BoxFuture<'static, Result<ListResourceTemplatesResult, McpFailure>>;
    fn all_resources(
        &self,
        options: McpRequestOptions,
    ) -> BoxFuture<'static, Result<Vec<Resource>, McpFailure>>;
    fn all_resource_templates(
        &self,
        options: McpRequestOptions,
    ) -> BoxFuture<'static, Result<Vec<ResourceTemplate>, McpFailure>>;
    fn read_resource(
        &self,
        uri: String,
        options: McpRequestOptions,
    ) -> BoxFuture<'static, Result<ReadResourceResult, McpFailure>>;
}

pub type ResourceServers = Arc<dyn Fn() -> Vec<Arc<dyn McpResourceServer>> + Send + Sync>;

fn is_mcp_app_resource(item: &Value) -> bool {
    let uri = item
        .get("uri")
        .or_else(|| item.get("uriTemplate"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let mime = item.get("mimeType").and_then(Value::as_str).unwrap_or("");
    uri.starts_with("ui://") || mime_has_mcp_app_profile(mime)
}

fn mime_has_mcp_app_profile(mime: &str) -> bool {
    let lowered = mime.to_lowercase();
    lowered.split(';').skip(1).any(|part| {
        let part = crate::utils::text::trim_js(part);
        let Some(value) = part.strip_prefix("profile") else {
            return false;
        };
        let value = crate::utils::text::trim_js(value);
        let Some(value) = value.strip_prefix('=') else {
            return false;
        };
        let value = crate::utils::text::trim_js(value).trim_matches('"');
        value == "mcp-app"
    })
}

fn listed(server: &str, item: &impl serde::Serialize) -> Value {
    let mut map = Map::new();
    map.insert("server".into(), Value::String(server.to_owned()));
    if let Ok(Value::Object(rest)) = serde_json::to_value(item) {
        for (key, value) in rest {
            if key != "_meta" && key != "icons" {
                map.insert(key, value);
            }
        }
    }
    Value::Object(map)
}

fn string_property(description: &str) -> Value {
    json!({ "type": "string", "description": description })
}

fn list_parameters() -> Value {
    json!({
        "type": "object",
        "properties": {
            "server": string_property("MCP server name. Omit to list every server with resources."),
            "cursor": string_property("Opaque cursor from a previous call with the same server; omit for the first page."),
        },
        "additionalProperties": false,
    })
}

fn read_parameters() -> Value {
    json!({
        "type": "object",
        "properties": {
            "server": string_property("MCP server name exactly as configured. Must match the 'server' field returned by list_mcp_resources."),
            "uri": string_property("Resource URI to read. Must be one of the URIs returned by list_mcp_resources."),
        },
        "required": ["server", "uri"],
        "additionalProperties": false,
    })
}

fn listing_errors() -> Value {
    json!({
        "type": "array",
        "description": "Servers that could not be listed",
        "items": {
            "type": "object",
            "properties": { "server": { "type": "string" }, "error": { "type": "string" } },
            "required": ["server", "error"],
        },
    })
}

fn list_output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "server": { "type": "string" },
            "resources": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "server": { "type": "string" },
                        "uri": { "type": "string" },
                        "name": { "type": "string" },
                        "title": { "type": "string" },
                        "description": { "type": "string" },
                        "mimeType": { "type": "string" },
                        "size": { "type": "number" },
                    },
                    "required": ["server", "uri", "name"],
                },
            },
            "nextCursor": { "type": "string" },
            "errors": listing_errors(),
        },
        "required": ["resources"],
    })
}

fn list_templates_output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "server": { "type": "string" },
            "resourceTemplates": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "server": { "type": "string" },
                        "uriTemplate": { "type": "string", "description": "RFC 6570 URI template" },
                        "name": { "type": "string" },
                        "title": { "type": "string" },
                        "description": { "type": "string" },
                        "mimeType": { "type": "string" },
                    },
                    "required": ["server", "uriTemplate", "name"],
                },
            },
            "nextCursor": { "type": "string" },
            "errors": listing_errors(),
        },
        "required": ["resourceTemplates"],
    })
}

fn read_output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "server": { "type": "string" },
            "uri": { "type": "string" },
            "contents": {
                "type": "array",
                "items": {
                    "anyOf": [
                        {
                            "type": "object",
                            "properties": { "uri": { "type": "string" }, "mimeType": { "type": "string" }, "text": { "type": "string" } },
                            "required": ["uri", "text"],
                        },
                        {
                            "type": "object",
                            "properties": { "uri": { "type": "string" }, "mimeType": { "type": "string" }, "blob": { "type": "string", "description": "base64" } },
                            "required": ["uri", "blob"],
                        },
                    ],
                },
            },
        },
        "required": ["server", "uri", "contents"],
    })
}

fn string_argument(params: &Value, key: &str) -> Result<Option<String>, String> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => {
            let value = crate::utils::text::trim_js(value);
            Ok((!value.is_empty()).then(|| value.to_owned()))
        }
        Some(_) => Err(format!("{key} must be a string")),
    }
}

async fn json_result(
    tool: &str,
    server: Option<String>,
    payload: Map<String, Value>,
    save_output: &McpOutputSaver,
) -> AgentToolResult {
    let text = Value::Object(payload.clone()).to_string();
    let limited = limit_mcp_content(vec![LlmContent::text(text)], Some(save_output)).await;
    AgentToolResult {
        content: Some(content_to_input(limited.content)),
        details: Some(
            McpToolDetails {
                server: server.unwrap_or_default(),
                tool: tool.to_owned(),
                full_output_path: limited.full_output_path,
            }
            .to_value(),
        ),
        structured_content: Some(Value::Object(payload)),
        ..AgentToolResult::default()
    }
}

type PageFuture = BoxFuture<'static, Result<(Vec<Value>, Option<String>), McpFailure>>;
type AllFuture = BoxFuture<'static, Result<Vec<Value>, McpFailure>>;
type PageFn = Arc<
    dyn Fn(Arc<dyn McpResourceServer>, Option<String>, McpRequestOptions) -> PageFuture
        + Send
        + Sync,
>;
type AllFn = Arc<dyn Fn(Arc<dyn McpResourceServer>, McpRequestOptions) -> AllFuture + Send + Sync>;

struct ResourceTools {
    servers: ResourceServers,
    save_output: McpOutputSaver,
}

impl ResourceTools {
    fn find_server(&self, name: &str) -> Result<Arc<dyn McpResourceServer>, String> {
        let servers = (self.servers)();
        if let Some(server) = servers.iter().find(|candidate| candidate.name() == name) {
            return Ok(server.clone());
        }
        let available = servers
            .iter()
            .map(|candidate| candidate.name())
            .collect::<Vec<_>>()
            .join(", ");
        Err(format!(
            "MCP server \"{name}\" has no resources{}",
            if available.is_empty() {
                String::new()
            } else {
                format!(". Servers with resources: {available}")
            }
        ))
    }

    async fn list(
        &self,
        params: &Value,
        abort: &McpAbort,
        key: &str,
        page: PageFn,
        all: AllFn,
    ) -> Result<Map<String, Value>, String> {
        let server_name = string_argument(params, SERVER_ARGUMENT)?;
        let cursor = string_argument(params, "cursor")?;
        let request = |server: &Arc<dyn McpResourceServer>| McpRequestOptions {
            signal: Some(abort.signal()),
            timeout_ms: Some(server.timeout_ms()),
            ..McpRequestOptions::default()
        };
        if let Some(server_name) = server_name {
            let server = self.find_server(&server_name)?;
            let (items, next_cursor) = page(server.clone(), cursor, request(&server))
                .await
                .map_err(|error| error.message())?;
            let mut payload = Map::new();
            payload.insert("server".into(), Value::String(server.name()));
            payload.insert(
                key.to_owned(),
                Value::Array(
                    items
                        .into_iter()
                        .filter(|item| !is_mcp_app_resource(item))
                        .collect(),
                ),
            );
            if let Some(next_cursor) = next_cursor {
                payload.insert("nextCursor".into(), Value::String(next_cursor));
            }
            return Ok(payload);
        }
        if cursor.is_some() {
            return Err("cursor can only be used when a server is specified".into());
        }
        let mut servers = (self.servers)();
        servers.sort_by(|a, b| {
            crate::extensions::codemode::tool::locale_compare(&a.name(), &b.name())
        });
        let results = futures::future::join_all(
            servers
                .iter()
                .map(|server| all(server.clone(), request(server))),
        )
        .await;
        let mut items = Vec::new();
        let mut errors = Vec::new();
        for (server, result) in servers.iter().zip(results) {
            match result {
                Ok(found) => {
                    items.extend(found.into_iter().filter(|item| !is_mcp_app_resource(item)))
                }
                Err(error) => {
                    errors.push(json!({ "server": server.name(), "error": error.message() }))
                }
            }
        }
        let mut payload = Map::new();
        payload.insert(key.to_owned(), Value::Array(items));
        if !errors.is_empty() {
            payload.insert("errors".into(), Value::Array(errors));
        }
        Ok(payload)
    }
}

pub struct McpResourceToolOptions {
    pub exposure: McpExposure,
    pub servers: ResourceServers,
    pub save_output: McpOutputSaver,
}

pub fn create_mcp_resource_tool_definitions(
    options: McpResourceToolOptions,
) -> Vec<ToolDefinition> {
    let tools = Arc::new(ResourceTools {
        servers: options.servers,
        save_output: options.save_output,
    });
    let exposure = to_tool_exposure(options.exposure);
    let read_only = ToolAnnotations {
        read_only_hint: Some(true),
        ..ToolAnnotations::default()
    };
    let definition = |name: &str,
                      description: &str,
                      parameters: Value,
                      output: Value,
                      execute: ExtensionToolExecute| {
        let mut definition = ToolDefinition::new_mcp(
            Tool {
                name: name.to_owned(),
                description: description.to_owned(),
                parameters,
                constrained_sampling: None,
            },
            name,
            execute,
            McpRegistration::resource(SERVER_ARGUMENT),
        );
        definition.options = ToolOptions {
            output_schema: Some(output),
            exposure,
            annotations: Some(read_only.clone()),
            ..ToolOptions::default()
        };
        definition
    };

    let list_resources: ExtensionToolExecute = {
        let tools = tools.clone();
        Arc::new(
            move |(execution, _): (ToolExecution, ExtensionToolContext)| {
                let tools = tools.clone();
                async move {
                    let abort = McpAbort::new(execution.signal.clone());
                    let page: PageFn = Arc::new(|server, cursor, options| {
                        let name = server.name();
                        let future = server.resources_page(cursor, options);
                        async move {
                            let result = future.await?;
                            Ok((
                                result
                                    .resources
                                    .iter()
                                    .map(|item| listed(&name, item))
                                    .collect(),
                                result.next_cursor,
                            ))
                        }
                        .boxed()
                    });
                    let all: AllFn = Arc::new(|server, options| {
                        let name = server.name();
                        let future = server.all_resources(options);
                        async move {
                            Ok(future
                                .await?
                                .iter()
                                .map(|item| listed(&name, item))
                                .collect())
                        }
                        .boxed()
                    });
                    let payload = tools
                        .list(&execution.args, &abort, "resources", page, all)
                        .await?;
                    Ok(json_result(
                        LIST_MCP_RESOURCES_TOOL,
                        string_argument(&execution.args, SERVER_ARGUMENT)?,
                        payload,
                        &tools.save_output,
                    )
                    .await)
                }
                .boxed()
            },
        )
    };
    let list_templates: ExtensionToolExecute = {
        let tools = tools.clone();
        Arc::new(
            move |(execution, _): (ToolExecution, ExtensionToolContext)| {
                let tools = tools.clone();
                async move {
                    let abort = McpAbort::new(execution.signal.clone());
                    let page: PageFn = Arc::new(|server, cursor, options| {
                        let name = server.name();
                        let future = server.resource_templates_page(cursor, options);
                        async move {
                            let result = future.await?;
                            Ok((
                                result
                                    .resource_templates
                                    .iter()
                                    .map(|item| listed(&name, item))
                                    .collect(),
                                result.next_cursor,
                            ))
                        }
                        .boxed()
                    });
                    let all: AllFn = Arc::new(|server, options| {
                        let name = server.name();
                        let future = server.all_resource_templates(options);
                        async move {
                            Ok(future
                                .await?
                                .iter()
                                .map(|item| listed(&name, item))
                                .collect())
                        }
                        .boxed()
                    });
                    let payload = tools
                        .list(&execution.args, &abort, "resourceTemplates", page, all)
                        .await?;
                    Ok(json_result(
                        LIST_MCP_RESOURCE_TEMPLATES_TOOL,
                        string_argument(&execution.args, SERVER_ARGUMENT)?,
                        payload,
                        &tools.save_output,
                    )
                    .await)
                }
                .boxed()
            },
        )
    };
    let read_resource: ExtensionToolExecute = {
        let tools = tools.clone();
        Arc::new(
            move |(execution, _): (ToolExecution, ExtensionToolContext)| {
                let tools = tools.clone();
                async move {
                    let server_name = string_argument(&execution.args, SERVER_ARGUMENT)?;
                    let uri = string_argument(&execution.args, "uri")?;
                    let Some(server_name) = server_name else {
                        return Err("server must be provided".to_owned());
                    };
                    let Some(uri) = uri else {
                        return Err("uri must be provided".to_owned());
                    };
                    let server = tools.find_server(&server_name)?;
                    let abort = McpAbort::new(execution.signal.clone());
                    let result = server
                        .read_resource(
                            uri.clone(),
                            McpRequestOptions {
                                signal: Some(abort.signal()),
                                timeout_ms: Some(server.timeout_ms()),
                                ..McpRequestOptions::default()
                            },
                        )
                        .await
                        .map_err(|error| error.message())?;
                    let many = result.contents.len() > 1;
                    let mut blocks = Vec::new();
                    for contents in &result.contents {
                        let (contents_uri, resource) = match contents {
                            ResourceContents::Text(text) => {
                                (text.uri.clone(), EmbeddedResource::Text(text.clone()))
                            }
                            ResourceContents::Blob(blob) => {
                                (blob.uri.clone(), EmbeddedResource::Blob(blob.clone()))
                            }
                        };
                        if many {
                            blocks.push(ContentBlock::text(format!("{contents_uri}:")));
                        }
                        blocks.push(ContentBlock::Resource(EmbeddedResourceContent {
                            resource,
                            annotations: None,
                            meta: None,
                        }));
                    }
                    let converted = to_mcp_model_content(
                        &server.name(),
                        &CallToolResult {
                            content: blocks,
                            ..CallToolResult::default()
                        },
                        &McpModelContentOptions {
                            save_output: Some(tools.save_output.clone()),
                            read_resource_tool: None,
                        },
                    )
                    .await;
                    let converted = if converted.is_empty() {
                        vec![LlmContent::text(format!("Resource {uri} is empty."))]
                    } else {
                        converted
                    };
                    let limited = limit_mcp_content(converted, Some(&tools.save_output)).await;
                    let contents: Vec<Value> = result
                        .contents
                        .iter()
                        .map(|contents| {
                            let mut value = serde_json::to_value(contents)
                                .expect("INFALLIBLE: resource contents hold only JSON values");
                            if let Value::Object(map) = &mut value {
                                map.remove("_meta");
                            }
                            value
                        })
                        .collect();
                    Ok(AgentToolResult {
                        content: Some(content_to_input(limited.content)),
                        details: Some(
                            McpToolDetails {
                                server: server.name(),
                                tool: READ_MCP_RESOURCE_TOOL.to_owned(),
                                full_output_path: limited.full_output_path,
                            }
                            .to_value(),
                        ),
                        structured_content: Some(
                            json!({ "server": server.name(), "uri": uri, "contents": contents }),
                        ),
                        ..AgentToolResult::default()
                    })
                }
                .boxed()
            },
        )
    };

    vec![
        definition(
            LIST_MCP_RESOURCES_TOOL,
            "Lists resources provided by MCP servers. Resources allow servers to share data that provides context to language models, such as files, database schemas, or application-specific information. Prefer resources over web search when possible.",
            list_parameters(),
            list_output_schema(),
            list_resources,
        ),
        definition(
            LIST_MCP_RESOURCE_TEMPLATES_TOOL,
            "Lists resource templates provided by MCP servers. Parameterized resource templates allow servers to share data that takes parameters and provides context to language models, such as files, database schemas, or application-specific information. Prefer resource templates over web search when possible.",
            list_parameters(),
            list_templates_output_schema(),
            list_templates,
        ),
        definition(
            READ_MCP_RESOURCE_TOOL,
            "Read a specific resource from an MCP server given the server name and resource URI.",
            read_parameters(),
            read_output_schema(),
            read_resource,
        ),
    ]
}
