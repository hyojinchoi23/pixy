use std::borrow::Cow;
use std::sync::{Arc, Weak};

use indexmap::IndexMap;
use serde_json::{Map, Value as Json};

use crate::number::{BigInt, number_to_string, parse_number};

pub type Object = IndexMap<String, Value>;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct StringValue(StringStorage);

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum StringStorage {
    Text(String),
    Units(Vec<u16>),
}

impl StringValue {
    pub fn from_units(units: Vec<u16>) -> Self {
        match String::from_utf16(&units) {
            Ok(text) => Self::from(text),
            Err(_) => Self(StringStorage::Units(units)),
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match &self.0 {
            StringStorage::Text(text) => Some(text),
            StringStorage::Units(_) => None,
        }
    }

    pub fn units(&self) -> Cow<'_, [u16]> {
        match &self.0 {
            StringStorage::Text(text) => Cow::Owned(text.encode_utf16().collect()),
            StringStorage::Units(units) => Cow::Borrowed(units),
        }
    }

    pub fn code_points(&self) -> usize {
        match &self.0 {
            StringStorage::Text(text) => text.chars().count(),
            StringStorage::Units(units) => char::decode_utf16(units.iter().copied()).count(),
        }
    }

    pub fn len_utf16(&self) -> usize {
        match &self.0 {
            StringStorage::Text(text) if text.is_ascii() => text.len(),
            StringStorage::Text(text) => text.encode_utf16().count(),
            StringStorage::Units(units) => units.len(),
        }
    }

    pub(crate) fn lossy(&self) -> Cow<'_, str> {
        match &self.0 {
            StringStorage::Text(text) => Cow::Borrowed(text),
            StringStorage::Units(units) => Cow::Owned(String::from_utf16_lossy(units)),
        }
    }
}

impl From<String> for StringValue {
    fn from(text: String) -> Self {
        Self(StringStorage::Text(text))
    }
}

impl From<&str> for StringValue {
    fn from(text: &str) -> Self {
        Self::from(text.to_owned())
    }
}

#[derive(Clone, Debug)]
pub enum Value {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    String(StringValue),
    Array(Arc<Vec<Value>>),
    Object(Arc<Object>),
    Bytes(Arc<Vec<u8>>),
    BigInt(BigInt),
    Date(Arc<str>),
    Map(Arc<Vec<(Value, Value)>>),
    Set(Arc<Vec<Value>>),
    SchemaLink(Weak<Object>),
}

impl From<&str> for Value {
    fn from(value: &str) -> Self {
        Self::String(value.into())
    }
}

impl From<Json> for Value {
    fn from(value: Json) -> Self {
        Self::from_json(value, false)
    }
}

impl Value {
    pub fn array(values: Vec<Value>) -> Self {
        Self::Array(Arc::new(values))
    }

    pub fn object(properties: Object) -> Self {
        Self::Object(Arc::new(properties))
    }

    pub fn bytes(data: Vec<u8>) -> Self {
        Self::Bytes(Arc::new(data))
    }

    pub fn cyclic_schema(build: impl FnOnce(Value) -> Object) -> Self {
        Self::Object(Arc::new_cyclic(|link| {
            build(Self::SchemaLink(link.clone()))
        }))
    }

    pub(crate) fn identity(&self) -> usize {
        match self {
            Self::Array(items) => Arc::as_ptr(items).addr(),
            Self::Object(props) => Arc::as_ptr(props).addr(),
            Self::SchemaLink(link) => link.as_ptr().addr(),
            _ => std::ptr::from_ref(self).addr(),
        }
    }

    pub(crate) fn same_value(&self, other: &Self, object_is: bool) -> bool {
        match (self, other) {
            (Self::Undefined, Self::Undefined) | (Self::Null, Self::Null) => true,
            (Self::Bool(left), Self::Bool(right)) => left == right,
            (Self::Number(left), Self::Number(right)) if object_is => {
                (left.is_nan() && right.is_nan()) || left.to_bits() == right.to_bits()
            }
            (Self::Number(left), Self::Number(right)) => left == right,
            (Self::String(left), Self::String(right)) => left == right,
            (Self::BigInt(left), Self::BigInt(right)) => left == right,
            (Self::Array(left), Self::Array(right)) => Arc::ptr_eq(left, right),
            (Self::Object(left), Self::Object(right)) => Arc::ptr_eq(left, right),
            (Self::Bytes(left), Self::Bytes(right)) => Arc::ptr_eq(left, right),
            (Self::Date(left), Self::Date(right)) => Arc::ptr_eq(left, right),
            (Self::Map(left), Self::Map(right)) => Arc::ptr_eq(left, right),
            (Self::Set(left), Self::Set(right)) => Arc::ptr_eq(left, right),
            _ => std::ptr::eq(self, other),
        }
    }

    pub(crate) fn json_string(&self) -> String {
        match self {
            Self::Undefined => "undefined".into(),
            Self::Number(number) if !number.is_finite() => "null".into(),
            Self::String(value) => match value.as_str() {
                Some(text) => serde_json::Value::String(text.into()).to_string(),
                None => {
                    use std::fmt::Write;
                    let mut quoted = String::from("\"");
                    for result in char::decode_utf16(value.units().iter().copied()) {
                        match result {
                            Ok(c) => {
                                let escaped = serde_json::Value::String(c.to_string()).to_string();
                                quoted.push_str(&escaped[1..escaped.len() - 1]);
                            }
                            Err(error) => {
                                let _ = write!(quoted, "\\u{:04x}", error.unpaired_surrogate());
                            }
                        }
                    }
                    quoted.push('"');
                    quoted
                }
            },
            Self::Array(items) => {
                let values = items
                    .iter()
                    .map(|value| {
                        if matches!(value, Self::Undefined) {
                            "null".into()
                        } else {
                            value.json_string()
                        }
                    })
                    .collect::<Vec<_>>();
                format!("[{}]", values.join(","))
            }
            Self::Object(fields) => {
                let values = fields
                    .iter()
                    .filter(|(_, value)| !matches!(value, Self::Undefined))
                    .map(|(key, value)| {
                        format!(
                            "{}:{}",
                            Self::from(key.as_str()).json_string(),
                            value.json_string()
                        )
                    })
                    .collect::<Vec<_>>();
                format!("{{{}}}", values.join(","))
            }
            Self::Bytes(bytes) => {
                let values = bytes
                    .iter()
                    .enumerate()
                    .map(|(index, byte)| format!("\"{index}\":{byte}"))
                    .collect::<Vec<_>>();
                format!("{{{}}}", values.join(","))
            }
            Self::Map(_) | Self::Set(_) => "{}".into(),
            Self::Date(text) => Self::from(text.as_ref()).json_string(),
            _ => self
                .js_string()
                .map_or_else(|_| "undefined".into(), Cow::into_owned),
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        self.as_string()?.as_str()
    }

    pub fn as_string(&self) -> Option<&StringValue> {
        match self {
            Self::String(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&Object> {
        match self {
            Self::Object(props) => Some(props),
            _ => None,
        }
    }

    pub fn own(&self, key: &str) -> Option<&Value> {
        self.as_object()?.get(key)
    }

    pub fn from_bridge(value: Json) -> Self {
        Self::from_json(value, true)
    }

    fn from_json(value: Json, bridge: bool) -> Self {
        match value {
            Json::Null => Self::Null,
            Json::Bool(value) => Self::Bool(value),
            Json::Number(value) => Self::Number(value.as_f64().unwrap_or(f64::NAN)),
            Json::String(value) => Self::String(value.into()),
            Json::Array(values) => Self::array(
                values
                    .into_iter()
                    .map(|v| Self::from_json(v, bridge))
                    .collect(),
            ),
            Json::Object(mut object) => {
                if bridge && object.len() == 1 {
                    if matches!(object.get("$object"), Some(Json::Object(_)))
                        && let Some(Json::Object(inner)) = object.remove("$object")
                    {
                        return Self::from_object(inner, bridge);
                    }
                    if let Some((key, value)) = object.iter().next()
                        && let Some(value) = Self::marker(key, value)
                    {
                        return value;
                    }
                }
                Self::from_object(object, bridge)
            }
        }
    }

    fn from_object(object: Map<String, Json>, bridge: bool) -> Self {
        let mut entries: Vec<_> = object.into_iter().collect();
        entries.sort_by_key(|(key, _)| array_index(key).unwrap_or(u32::MAX));
        Self::object(
            entries
                .into_iter()
                .map(|(key, value)| (key, Self::from_json(value, bridge)))
                .collect(),
        )
    }

    fn marker(key: &str, value: &Json) -> Option<Self> {
        match key {
            "$undefined" if value.as_bool() == Some(true) => Some(Self::Undefined),
            "$num" => Some(Self::Number(match value.as_str()? {
                "NaN" => f64::NAN,
                "Infinity" => f64::INFINITY,
                "-Infinity" => f64::NEG_INFINITY,
                "-0" => -0.0,
                _ => return None,
            })),
            "$utf16" => {
                let units = value
                    .as_array()?
                    .iter()
                    .map(|v| u16::try_from(v.as_u64()?).ok())
                    .collect::<Option<_>>()?;
                Some(Self::String(StringValue::from_units(units)))
            }
            "$bigint" => Some(Self::BigInt(BigInt::parse(value.as_str()?)?)),
            "$bytes" | "$buffer" => {
                let bytes = value
                    .as_array()?
                    .iter()
                    .map(|v| u8::try_from(v.as_u64()?).ok())
                    .collect::<Option<_>>()?;
                Some(Self::bytes(bytes))
            }
            "$date" => Some(Self::Date(Arc::from(value.as_str()?))),
            "$set" => Some(Self::Set(Arc::new(
                value
                    .as_array()?
                    .iter()
                    .cloned()
                    .map(Self::from_bridge)
                    .collect(),
            ))),
            "$map" => {
                let pairs = value
                    .as_array()?
                    .iter()
                    .map(|v| {
                        let [key, value] = v.as_array()?.as_slice() else {
                            return None;
                        };
                        Some((
                            Self::from_bridge(key.clone()),
                            Self::from_bridge(value.clone()),
                        ))
                    })
                    .collect::<Option<_>>()?;
                Some(Self::Map(Arc::new(pairs)))
            }
            _ => None,
        }
    }

    pub(crate) fn numeric(&self) -> Result<f64, String> {
        Ok(match self {
            Self::Undefined => f64::NAN,
            Self::Null => 0.0,
            Self::Bool(value) => f64::from(u8::from(*value)),
            Self::Number(value) => *value,
            Self::Date(value) => chrono::DateTime::parse_from_rfc3339(value)
                .map(|date| date.timestamp_millis() as f64)
                .unwrap_or(f64::NAN),
            Self::BigInt(_) => {
                return Err(
                    "TypeError: Cannot mix BigInt and other types, use explicit conversions".into(),
                );
            }
            value => parse_number(&value.js_string()?),
        })
    }

    pub(crate) fn js_string(&self) -> Result<Cow<'_, str>, String> {
        Ok(match self {
            Self::Undefined => Cow::Borrowed("undefined"),
            Self::Null => Cow::Borrowed("null"),
            Self::Bool(true) => Cow::Borrowed("true"),
            Self::Bool(false) => Cow::Borrowed("false"),
            Self::Number(value) => Cow::Owned(number_to_string(*value)),
            Self::String(value) => value.lossy(),
            Self::Array(values) => {
                let mut text = String::new();
                for (index, value) in values.iter().enumerate() {
                    if index != 0 {
                        text.push(',');
                    }
                    if !matches!(value, Self::Null | Self::Undefined) {
                        text.push_str(&value.js_string()?);
                    }
                }
                Cow::Owned(text)
            }
            Self::Bytes(bytes) => Cow::Owned(
                bytes
                    .iter()
                    .map(u8::to_string)
                    .collect::<Vec<_>>()
                    .join(","),
            ),
            Self::BigInt(value) => Cow::Owned(value.to_string()),
            Self::Date(value) => Cow::Borrowed(value),
            Self::Map(_) => Cow::Borrowed("[object Map]"),
            Self::Set(_) => Cow::Borrowed("[object Set]"),
            Self::Object(props) if props.contains_key("toString") => {
                return Err("TypeError: Cannot convert object to primitive value".into());
            }
            Self::Object(_) | Self::SchemaLink(_) => Cow::Borrowed("[object Object]"),
        })
    }

    pub(crate) fn indexed(&self, index: usize) -> Cow<'_, Value> {
        match self {
            Self::Array(values) => Cow::Borrowed(values.get(index).unwrap_or(&Self::Undefined)),
            Self::Object(values) => {
                Cow::Borrowed(values.get(&index.to_string()).unwrap_or(&Self::Undefined))
            }
            Self::Bytes(bytes) => bytes
                .get(index)
                .map_or(Cow::Borrowed(&Self::Undefined), |byte| {
                    Cow::Owned(Self::Number(f64::from(*byte)))
                }),
            _ => Cow::Borrowed(&Self::Undefined),
        }
    }
}

pub(crate) fn array_index(key: &str) -> Option<u32> {
    if key.is_empty()
        || (key.len() > 1 && key.starts_with('0'))
        || !key.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    key.parse().ok().filter(|&index| index != u32::MAX)
}
