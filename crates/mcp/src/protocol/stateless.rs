//! Wire rules of the stateless MCP revision (2026-07-28): request metadata, result types, and the
//! `server/discover` result.

use serde_json::{Map, Value};

use super::jsonrpc::{JSON_RPC_ERROR_CODES, McpFailure};
use super::types::{
    ClientCapabilities, DiscoverResult, Implementation, InputRequest, LoggingLevel,
    STATELESS_PROTOCOL_VERSION, SubscriptionFilter,
};
use crate::js::js_string;

/// Error code of a request whose `Mcp-*` headers do not match its body (MCP 2026-07-28).
pub const HEADER_MISMATCH_ERROR_CODE: i64 = -32020;

/// Error codes MCP 2026-07-28 reserves: header mismatch, missing required client capability, and
/// unsupported protocol version. Only servers of that revision send them.
pub const STATELESS_ERROR_CODES: [i64; 3] = [HEADER_MISMATCH_ERROR_CODE, -32021, -32022];

/// What every stateless request declares about the client in its `_meta`.
#[derive(Clone, Debug)]
pub struct StatelessRequestMeta {
    pub client_info: Implementation,
    pub client_capabilities: ClientCapabilities,
    pub log_level: Option<LoggingLevel>,
}

/// `params` with the stateless request metadata added to its `_meta`, keeping the `_meta` keys it has.
pub fn with_stateless_meta(
    params: Option<&Map<String, Value>>,
    meta: &StatelessRequestMeta,
) -> Map<String, Value> {
    let mut result = params.cloned().unwrap_or_default();
    let mut merged = match result.get("_meta") {
        Some(Value::Object(existing)) => existing.clone(),
        _ => Map::new(),
    };
    merged.insert(
        "io.modelcontextprotocol/protocolVersion".into(),
        Value::from(STATELESS_PROTOCOL_VERSION),
    );
    merged.insert(
        "io.modelcontextprotocol/clientInfo".into(),
        serde_json::to_value(&meta.client_info).unwrap_or(Value::Null),
    );
    merged.insert(
        "io.modelcontextprotocol/clientCapabilities".into(),
        serde_json::to_value(&meta.client_capabilities).unwrap_or(Value::Null),
    );
    if let Some(level) = meta.log_level {
        merged.insert(
            "io.modelcontextprotocol/logLevel".into(),
            serde_json::to_value(level).unwrap_or(Value::Null),
        );
    }
    result.insert("_meta".into(), Value::Object(merged));
    result
}

/// A result of a stateless request, by `resultType`.
#[derive(Clone, Debug, PartialEq)]
pub enum StatelessResult {
    Complete(Value),
    InputRequired {
        input_requests: Map<String, Value>,
        request_state: Option<String>,
    },
    /// A result type an MCP extension defines (`upload_required`, say); the whole result, unchecked.
    Extension {
        result_type: String,
        result: Map<String, Value>,
    },
}

fn invalid(message: impl Into<String>) -> McpFailure {
    McpFailure::rpc(JSON_RPC_ERROR_CODES.invalid_request, message)
}

/// Read the `resultType` of a stateless result (wire input). A result without one is complete; other
/// result types than the base protocol's are left to the caller, which knows the extensions it supports.
pub fn read_stateless_result(method: &str, value: Value) -> Result<StatelessResult, McpFailure> {
    let Value::Object(object) = &value else {
        return Err(invalid(format!("Invalid MCP {method} result")));
    };
    let result_type = object.get("resultType");
    let input_requests = object.get("inputRequests");
    let request_state = object.get("requestState");
    match result_type {
        None => return Ok(StatelessResult::Complete(value)),
        Some(Value::String(kind)) if kind == "complete" => {
            return Ok(StatelessResult::Complete(value));
        }
        Some(Value::String(_)) => {}
        Some(other) => {
            return Err(invalid(format!(
                "Unsupported MCP {method} result type: {}",
                js_string(other)
            )));
        }
    }
    let result_type = result_type
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if result_type != "input_required" {
        return Ok(StatelessResult::Extension {
            result_type,
            result: object.clone(),
        });
    }
    if let Some(requests) = input_requests
        && !is_input_requests(requests)
    {
        return Err(invalid(format!(
            "Invalid input requests in MCP {method} result"
        )));
    }
    if let Some(state) = request_state
        && !state.is_string()
    {
        return Err(invalid(format!(
            "Invalid request state in MCP {method} result"
        )));
    }
    if input_requests.is_none() && request_state.is_none() {
        return Err(invalid(format!(
            "MCP {method} result requires input but names neither input requests nor request state"
        )));
    }
    Ok(StatelessResult::InputRequired {
        input_requests: input_requests
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default(),
        request_state: request_state.and_then(Value::as_str).map(str::to_owned),
    })
}

fn is_input_requests(value: &Value) -> bool {
    let Value::Object(requests) = value else {
        return false;
    };
    requests.values().all(|request| {
        request.as_object().is_some_and(|request| {
            request.get("method").is_some_and(Value::is_string)
                && request.get("params").is_none_or(Value::is_object)
        })
    })
}

pub fn input_request_of(value: &Value) -> Option<InputRequest> {
    serde_json::from_value(value.clone()).ok()
}

/// Validate a `server/discover` result (wire input), with the server's name and version from its `_meta`.
pub fn validate_discover_result(
    value: Value,
) -> Result<(DiscoverResult, Option<Implementation>), McpFailure> {
    let fail = || invalid("Invalid MCP server/discover result");
    let Value::Object(object) = &value else {
        return Err(fail());
    };
    let versions_ok = object
        .get("supportedVersions")
        .and_then(Value::as_array)
        .is_some_and(|versions| versions.iter().all(Value::is_string));
    let capabilities_ok = object.get("capabilities").is_some_and(Value::is_object);
    let instructions_ok = object.get("instructions").is_none_or(Value::is_string);
    if !versions_ok || !capabilities_ok || !instructions_ok {
        return Err(fail());
    }
    let result: DiscoverResult = serde_json::from_value(value.clone()).map_err(|_| fail())?;
    let info = object
        .get("_meta")
        .and_then(Value::as_object)
        .and_then(|meta| meta.get("io.modelcontextprotocol/serverInfo"))
        .and_then(Value::as_object);
    let server_info = info.and_then(|info| {
        let name = info.get("name")?.as_str()?;
        let version = info.get("version")?.as_str()?;
        Some(Implementation {
            name: name.to_owned(),
            version: version.to_owned(),
            title: info.get("title").and_then(Value::as_str).map(str::to_owned),
        })
    });
    Ok((result, server_info))
}

/// The subscription a notification belongs to (`_meta`), by the id of its `subscriptions/listen` request.
pub fn subscription_id_of(params: Option<&Value>) -> Option<&Value> {
    params?
        .get("_meta")?
        .as_object()?
        .get("io.modelcontextprotocol/subscriptionId")
}

/// The notification types a `notifications/subscriptions/acknowledged` agrees to (wire input); others are left out.
pub fn read_subscription_filter(params: Option<&Value>) -> SubscriptionFilter {
    let Some(Value::Object(value)) = params.and_then(|params| params.get("notifications")) else {
        return SubscriptionFilter::default();
    };
    let flag = |key: &str| value.get(key).and_then(Value::as_bool);
    let uris = value
        .get("resourceSubscriptions")
        .and_then(Value::as_array)
        .filter(|uris| uris.iter().all(Value::is_string))
        .map(|uris| {
            uris.iter()
                .filter_map(|uri| uri.as_str().map(str::to_owned))
                .collect()
        });
    SubscriptionFilter {
        tools_list_changed: flag("toolsListChanged"),
        prompts_list_changed: flag("promptsListChanged"),
        resources_list_changed: flag("resourcesListChanged"),
        resource_subscriptions: uris,
    }
}
