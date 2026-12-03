use std::sync::{Arc, OnceLock};

use pixy_schema::{CoercingValidator, CompileOptions, UnresolvedRefs};
use serde_json::{Map, Value};

use crate::types::{StreamError, Tool, ToolCall};

/// A tool declaration bound to its compiled validator, built on first use; every validation of the tool shares it.
pub struct ToolValidator {
    tool: Arc<Tool>,
    compiled: OnceLock<Result<CoercingValidator, String>>,
}

impl ToolValidator {
    pub fn new(tool: Arc<Tool>) -> Self {
        Self {
            tool,
            compiled: OnceLock::new(),
        }
    }

    pub fn declaration(&self) -> &Arc<Tool> {
        &self.tool
    }

    pub fn validate(&self, tool_call: &ToolCall) -> Result<Value, StreamError> {
        validate_with(self, tool_call)
    }

    fn compiled(&self) -> Result<&CoercingValidator, StreamError> {
        self.compiled
            .get_or_init(|| {
                pixy_schema::compile_coercing(
                    self.tool.parameters.clone(),
                    CompileOptions {
                        formats: pixy_schema::formats::formats(),
                        unresolved_refs: UnresolvedRefs::Reject,
                        ..Default::default()
                    },
                )
            })
            .as_ref()
            .map_err(|error| StreamError::new(error.clone()))
    }
}

fn format_validation_path(pointer: &str) -> String {
    match pointer.strip_prefix('/') {
        None => "root".into(),
        Some(path) => path
            .split('/')
            .map(|segment| segment.replace("~1", "/").replace("~0", "~"))
            .collect::<Vec<_>>()
            .join("."),
    }
}

pub fn validate_tool_call(
    tools: &[ToolValidator],
    tool_call: &ToolCall,
) -> Result<Value, StreamError> {
    tools
        .iter()
        .find(|tool| tool.tool.name == tool_call.name)
        .ok_or_else(|| StreamError::new(format!("Tool \"{}\" not found", tool_call.name)))?
        .validate(tool_call)
}

/// Validates against a tool that is not kept, so the validator is built for this one call.
pub fn validate_tool_arguments(tool: &Tool, tool_call: &ToolCall) -> Result<Value, StreamError> {
    ToolValidator::new(Arc::new(tool.clone())).validate(tool_call)
}

fn validate_with(validator: &ToolValidator, tool_call: &ToolCall) -> Result<Value, StreamError> {
    if let Some(error) = tool_call
        .arguments_error
        .as_deref()
        .filter(|error| !error.is_empty())
    {
        return Err(StreamError::new(format!(
            "Invalid arguments for tool \"{}\": {error}",
            tool_call.name
        )));
    }
    let validator = validator.compiled()?;
    let copy = pixy_schema::Value::from(tool_call.arguments.clone());
    match validator.parse(&copy) {
        Ok(value) => Ok(schema_json(&value)),
        Err(errors) => {
            let lines = errors
                .iter()
                .map(|error| {
                    format!(
                        "  - {}: {}",
                        format_validation_path(&error.path),
                        error.message
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            let arguments = serde_json::to_string_pretty(&tool_call.arguments)
                .unwrap_or_else(|_| tool_call.arguments.to_string());
            Err(StreamError::new(format!(
                "Validation failed for tool \"{}\":\n{lines}\n\nReceived arguments:\n{arguments}",
                tool_call.name
            )))
        }
    }
}

fn schema_json(value: &pixy_schema::Value) -> Value {
    use pixy_schema::Value as Schema;
    match value {
        Schema::Bool(value) => Value::Bool(*value),
        Schema::Number(value)
            if value.fract() == 0.0
                && value.abs() < 9.223_372_036_854_775e18
                && (*value != 0.0 || value.is_sign_positive()) =>
        {
            Value::from(*value as i64)
        }
        Schema::Number(value) => Value::from(*value),
        Schema::String(value) => Value::String(String::from_utf16_lossy(&value.units())),
        Schema::Array(array) => Value::Array(array.iter().map(schema_json).collect()),
        Schema::Object(object) => Value::Object(
            object
                .iter()
                .filter(|(_, value)| !matches!(value, Schema::Undefined))
                .map(|(key, value)| (key.clone(), schema_json(value)))
                .collect::<Map<_, _>>(),
        ),
        _ => Value::Null,
    }
}
