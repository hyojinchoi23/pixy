use std::collections::HashMap;

use serde_json::{Map, Value, json};

use crate::types::{
    ConstrainedSampling, ConstrainedSamplingConfig, StreamError, StrictSampling, Tool,
};

const UNSUPPORTED_STRICT_SCHEMA_KEYS: [&str; 16] = [
    "$ref",
    "$defs",
    "definitions",
    "allOf",
    "oneOf",
    "patternProperties",
    "dependentSchemas",
    "dependencies",
    "unevaluatedProperties",
    "propertyNames",
    "contains",
    "prefixItems",
    "not",
    "if",
    "then",
    "else",
];

fn has_type(schema: &Value, name: &str) -> bool {
    let value = &schema["type"];
    value == name
        || value
            .as_array()
            .is_some_and(|types| types.iter().any(|value| value == name))
}

fn is_structured(schema: &Value) -> bool {
    has_type(schema, "object")
        || has_type(schema, "array")
        || schema.get("properties").is_some()
        || schema.get("items").is_some()
}

fn allows_null(schema: &Value) -> bool {
    has_type(schema, "null")
        || schema.get("const").is_some_and(Value::is_null)
        || schema["enum"]
            .as_array()
            .is_some_and(|values| values.contains(&Value::Null))
        || schema["anyOf"]
            .as_array()
            .is_some_and(|variants| variants.iter().any(allows_null))
}

fn make_node_strict(
    schema: &mut Value,
    unsupported: impl Fn(&str, &Value) -> bool + Copy,
) -> Result<(), String> {
    let object = schema
        .as_object_mut()
        .ok_or("boolean schemas are unsupported")?;
    for key in UNSUPPORTED_STRICT_SCHEMA_KEYS {
        if object.contains_key(key) {
            return Err(format!("{key} schemas are unsupported"));
        }
    }
    if let Some((key, _)) = object.iter().find(|(key, value)| unsupported(key, value)) {
        return Err(format!("{key} schemas are unsupported"));
    }
    if ["type", "anyOf", "enum"]
        .iter()
        .all(|&key| !object.contains_key(key))
    {
        return Err("schemas without a type are unsupported".into());
    }
    if let Some(any_of) = object.get_mut("anyOf") {
        let variants = any_of
            .as_array_mut()
            .filter(|variants| !variants.is_empty())
            .ok_or("anyOf must contain at least one schema")?;
        for variant in variants {
            if is_structured(variant) {
                return Err("object and array unions are unsupported".into());
            }
            make_node_strict(variant, unsupported)?;
        }
    }
    if let Some(items) = object.get_mut("items") {
        if items.is_array() {
            return Err("tuple schemas are unsupported".into());
        }
        make_node_strict(items, unsupported)?;
    }
    if object.get("type").is_none_or(|value| value != "object") {
        return if object.contains_key("properties") {
            Err("properties require type object".into())
        } else {
            Ok(())
        };
    }
    if object
        .get("additionalProperties")
        .is_some_and(|value| value.as_bool() != Some(false))
    {
        return Err("schema-valued or true additionalProperties is unsupported".into());
    }
    if object
        .get("properties")
        .is_some_and(|value| !value.is_object())
    {
        return Err("object properties must be a schema map".into());
    }
    let required = match object.get("required") {
        None => Vec::new(),
        Some(value) => value
            .as_array()
            .and_then(|values| {
                values
                    .iter()
                    .map(|value| value.as_str().map(str::to_owned))
                    .collect::<Option<Vec<_>>>()
            })
            .ok_or("object required must be a string array")?,
    };
    let mut property_names = Vec::new();
    if let Some(properties) = object.get_mut("properties").and_then(Value::as_object_mut) {
        if required.iter().any(|key| !properties.contains_key(key)) {
            return Err("required contains an unknown property".into());
        }
        for (key, property) in properties {
            property_names.push(key.clone());
            make_node_strict(property, unsupported)?;
            if !required.contains(key) && !allows_null(property) {
                let original = std::mem::take(property);
                *property = json!({ "anyOf": [original, { "type": "null" }] });
            }
        }
    } else if !required.is_empty() {
        return Err("required contains an unknown property".into());
    }
    object.insert("required".into(), json!(property_names));
    object.insert("additionalProperties".into(), Value::Bool(false));
    Ok(())
}

pub(super) fn strict_tool_parameters(
    tool: &Tool,
    supported: bool,
) -> Result<Option<Value>, StreamError> {
    strict_tool_parameters_with(tool, supported, |_, _| false)
}

pub(super) fn strict_tool_parameters_with(
    tool: &Tool,
    supported: bool,
    unsupported: impl Fn(&str, &Value) -> bool + Copy,
) -> Result<Option<Value>, StreamError> {
    let Some(ConstrainedSampling::Config(ConstrainedSamplingConfig::JsonSchema { strict })) =
        &tool.constrained_sampling
    else {
        return Ok(None);
    };

    let strict_parameters = (|| {
        if !supported {
            return Err("strict tools are unsupported".into());
        }
        let mut schema = tool.parameters.clone();
        if !schema.is_object() {
            return Err("root schema must have type object".into());
        }
        make_node_strict(&mut schema, unsupported)?;
        if schema["type"] != "object" {
            return Err("root schema must have type object".into());
        }
        Ok::<_, String>(schema)
    })();
    match strict_parameters {
        Ok(schema) => Ok(Some(schema)),
        Err(error) if *strict == StrictSampling::Require => Err(StreamError::new(format!(
            "Tool \"{}\" requires JSON-schema constrained sampling, but {error}.",
            tool.name,
        ))),
        Err(_) => Ok(None),
    }
}

pub(super) struct Grammar<'a> {
    pub syntax: &'static str,
    pub definition: &'a str,
    pub input_property: &'a str,
}

pub(super) fn resolve_grammar(
    tool: &Tool,
    supported: bool,
) -> Result<Option<Grammar<'_>>, StreamError> {
    let Some(ConstrainedSampling::Config(ConstrainedSamplingConfig::Grammar { variants })) =
        &tool.constrained_sampling
    else {
        return Ok(None);
    };
    if !supported {
        return Ok(None);
    }
    let error = |reason| {
        StreamError::new(format!(
            "Tool \"{}\" cannot use grammar constrained sampling: {reason}.",
            tool.name
        ))
    };
    let (syntax, definition) = [
        ("lark", &variants.openai_lark),
        ("regex", &variants.openai_regex),
    ]
    .into_iter()
    .find_map(|(syntax, value)| {
        value
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .map(|value| (syntax, value))
    })
    .ok_or_else(|| error("no supported grammar variant was provided"))?;
    let schema = &tool.parameters;
    if schema["type"] != "object" {
        return Err(error(
            "grammar constrained sampling requires an object parameter schema",
        ));
    }
    let input_property = schema["required"]
        .as_array()
        .filter(|required| required.len() == 1)
        .and_then(|required| required.first())
        .and_then(Value::as_str)
        .ok_or_else(|| {
            error("grammar constrained sampling requires exactly one required string property")
        })?;
    let Some(property) = schema["properties"].get(input_property) else {
        return Err(error(&format!(
            "grammar constrained sampling requires a properties entry for {input_property}"
        )));
    };
    if property["type"] != "string" {
        return Err(error(&format!(
            "grammar constrained sampling property {input_property} must have type string"
        )));
    }
    Ok(Some(Grammar {
        syntax,
        definition,
        input_property,
    }))
}

pub(super) fn grammar_input_properties<'a>(
    tools: impl IntoIterator<Item = &'a Tool>,
    supported: bool,
) -> Result<HashMap<String, String>, StreamError> {
    let mut properties = HashMap::new();
    for tool in tools {
        if let Some(grammar) = resolve_grammar(tool, supported)? {
            properties.insert(tool.name.clone(), grammar.input_property.into());
        }
    }
    Ok(properties)
}

#[derive(Default)]
pub(super) struct GrammarInput {
    pub input: String,
    started: bool,
}

impl GrammarInput {
    pub fn append(&mut self, property: &str, delta: &str) -> String {
        self.input.push_str(delta);
        let escaped = json!(delta).to_string();
        self.start(property) + &escaped[1..escaped.len() - 1]
    }

    pub fn arguments(&self, property: &str) -> Value {
        Value::Object(Map::from_iter([(
            property.into(),
            Value::String(self.input.clone()),
        )]))
    }

    pub fn close(&mut self, property: &str) -> String {
        self.start(property) + "\"}"
    }

    fn start(&mut self, property: &str) -> String {
        if std::mem::replace(&mut self.started, true) {
            String::new()
        } else {
            format!("{{{}:\"", json!(property))
        }
    }
}
