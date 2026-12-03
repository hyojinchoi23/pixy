use crate::{Object, Value};

pub type Schema = Value;
pub type Annotations = Object;
pub type LengthBounds = Object;
pub type NumberBounds = Object;
pub type BigintBounds = Object;
pub type Properties = indexmap::IndexMap<String, Optional>;

#[derive(Clone, Debug)]
pub enum Optional {
    Required(Schema),
    Optional(Schema),
}

impl From<Schema> for Optional {
    fn from(schema: Schema) -> Self {
        Self::Required(schema)
    }
}

pub fn opt(schema: Schema) -> Optional {
    Optional::Optional(schema)
}

pub fn r#str(options: Object) -> Schema {
    typed("string", [], options)
}

pub fn num(options: NumberBounds) -> Schema {
    typed("number", [], options)
}

pub fn int(options: NumberBounds) -> Schema {
    typed("integer", [], options)
}

pub fn bigint(options: BigintBounds) -> Schema {
    typed("bigint", [], options)
}

pub fn bool(options: Annotations) -> Schema {
    typed("boolean", [], options)
}

pub fn nul(options: Annotations) -> Schema {
    typed("null", [], options)
}

pub fn bytes(options: LengthBounds) -> Schema {
    typed("bytes", [], options)
}

pub fn unknown(options: Annotations) -> Schema {
    Value::object(options)
}

pub fn lit(value: Value, options: Annotations) -> Schema {
    with_options([("const", value)], options)
}

pub fn one_of(values: Vec<Value>, options: Annotations) -> Schema {
    with_options([("enum", Value::array(values))], options)
}

pub fn union(schemas: Vec<Schema>, options: Annotations) -> Schema {
    with_options([("anyOf", Value::array(schemas))], options)
}

pub fn nullable(schema: Schema, options: Annotations) -> Schema {
    union(vec![schema, nul(Object::new())], options)
}

pub fn arr(items: Schema, options: Object) -> Schema {
    typed("array", [("items", items)], options)
}

pub fn tuple(items: Vec<Schema>, options: Annotations) -> Schema {
    let length = items.len();
    typed(
        "array",
        [
            ("prefixItems", Value::array(items)),
            ("items", Value::Bool(false)),
            ("minItems", Value::Number(length as f64)),
        ],
        options,
    )
}

pub fn map(value: Schema, options: Annotations) -> Schema {
    typed("object", [("additionalProperties", value)], options)
}

pub fn r#unsafe(schema: Schema) -> Schema {
    schema
}

pub fn recursive(id: &str, build: impl FnOnce(Schema) -> Schema) -> Schema {
    let reference = with_options([("$ref", Value::from(id))], Object::new());
    let schema = build(reference);
    let mut props = schema.as_object().cloned().unwrap_or_default();
    props.insert("$id".into(), Value::from(id));
    Value::object(props)
}

pub fn obj(properties: Properties, mut options: Annotations) -> Schema {
    let open = matches!(options.shift_remove("open"), Some(Value::Bool(true)));
    let mut props = Object::new();
    let mut required = Vec::new();
    for (name, property) in properties {
        let schema = match property {
            Optional::Optional(schema) => schema,
            Optional::Required(schema) => {
                required.push(Value::from(name.as_str()));
                schema
            }
        };
        props.insert(name, schema);
    }
    let mut fields = Object::from([
        ("type".into(), Value::from("object")),
        ("properties".into(), Value::object(props)),
    ]);
    if !required.is_empty() {
        fields.insert("required".into(), Value::array(required));
    }
    if !open {
        fields.insert("additionalProperties".into(), Value::Bool(false));
    }
    fields.extend(options);
    Value::object(fields)
}

fn typed(
    kind: &str,
    keywords: impl IntoIterator<Item = (&'static str, Value)>,
    options: Object,
) -> Schema {
    with_options(
        std::iter::once(("type", Value::from(kind))).chain(keywords),
        options,
    )
}

fn with_options(
    keywords: impl IntoIterator<Item = (&'static str, Value)>,
    options: Object,
) -> Schema {
    let mut props: Object = keywords
        .into_iter()
        .map(|(keyword, value)| (keyword.to_owned(), value))
        .collect();
    props.extend(options);
    Value::object(props)
}
