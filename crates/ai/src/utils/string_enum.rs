use serde_json::{Map, Value, json};

#[derive(Clone, Debug, Default)]
pub struct StringEnumOptions {
    pub description: Option<String>,
    pub default: Option<String>,
}

pub fn string_enum(values: &[&str], options: StringEnumOptions) -> Value {
    let mut schema = Map::new();
    schema.insert("type".into(), json!("string"));
    schema.insert("enum".into(), json!(values));
    if let Some(description) = options.description.filter(|text| !text.is_empty()) {
        schema.insert("description".into(), Value::String(description));
    }
    if let Some(default) = options.default.filter(|text| !text.is_empty()) {
        schema.insert("default".into(), Value::String(default));
    }
    Value::Object(schema)
}
