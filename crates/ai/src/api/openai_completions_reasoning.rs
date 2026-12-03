use serde_json::{Map, Value, json};

use crate::types::{ThinkingContent, ToolCall};

pub(super) const REASONING_FIELDS: [&str; 3] = ["reasoning_content", "reasoning", "reasoning_text"];

pub(super) enum ThinkingSignature {
    Field(String),
    Details(Vec<Value>),
    Opaque {
        field: Option<String>,
        opaque: String,
    },
}

impl ThinkingSignature {
    pub fn encode(self) -> String {
        match self {
            Self::Field(field) => field,
            Self::Details(details) => Value::Array(details).to_string(),
            Self::Opaque { field, opaque } => {
                let mut signature = Map::new();
                if let Some(field) = field {
                    signature.insert("field".into(), Value::String(field));
                }
                signature.insert("reasoning_opaque".into(), Value::String(opaque));
                Value::Object(signature).to_string()
            }
        }
    }

    pub fn field(&self) -> Option<&str> {
        match self {
            Self::Field(field) => Some(field),
            Self::Opaque { field, .. } => field.as_deref(),
            Self::Details(_) => None,
        }
    }
}

fn is_reasoning_field(field: &str) -> bool {
    REASONING_FIELDS.contains(&field)
}

fn decode(signature: &str) -> Option<ThinkingSignature> {
    if is_reasoning_field(signature) {
        return Some(ThinkingSignature::Field(signature.into()));
    }
    match signature.as_bytes().first()? {
        b'[' => {
            let details = serde_json::from_str::<Vec<Value>>(signature).ok()?;
            (!details.is_empty() && details.iter().all(is_valid_detail))
                .then_some(ThinkingSignature::Details(details))
        }
        b'{' => {
            let data: Value = serde_json::from_str(signature).ok()?;
            let opaque = data["reasoning_opaque"]
                .as_str()
                .filter(|opaque| !opaque.is_empty())?;
            let field = match data.get("field") {
                Some(value) => Some(
                    value
                        .as_str()
                        .filter(|field| is_reasoning_field(field))?
                        .into(),
                ),
                None => None,
            };
            Some(ThinkingSignature::Opaque {
                field,
                opaque: opaque.into(),
            })
        }
        _ => None,
    }
}

fn valid_common(detail: &Value) -> bool {
    detail.is_object()
        && detail
            .get("id")
            .is_none_or(|id| id.is_null() || id.is_string())
        && detail.get("format").is_none_or(Value::is_string)
        && detail.get("index").is_none_or(Value::is_number)
}

fn is_valid_detail(detail: &Value) -> bool {
    valid_common(detail)
        && match detail["type"].as_str() {
            Some("reasoning.summary") => detail["summary"].is_string(),
            Some("reasoning.encrypted") => detail["data"].is_string(),
            Some("reasoning.text") => {
                detail["text"].is_string()
                    && detail
                        .get("signature")
                        .is_none_or(|signature| signature.is_null() || signature.is_string())
            }
            _ => false,
        }
}

pub(super) fn parse_reasoning_detail(detail: &Value) -> Option<Value> {
    if is_valid_detail(detail) {
        Some(detail.clone())
    } else if valid_common(detail)
        && detail["type"] == "reasoning.text"
        && detail["text"].is_null()
        && detail["signature"]
            .as_str()
            .is_some_and(|signature| !signature.is_empty())
    {
        let mut detail = detail.clone();
        detail["text"] = json!("");
        Some(detail)
    } else {
        None
    }
}

pub(super) fn append_reasoning_detail(details: &mut Vec<Value>, detail: Value) {
    if let Some(last) = details.last_mut()
        && (last.get("index").is_none()
            || detail.get("index").is_none()
            || last["index"] == detail["index"])
        && last["type"] == detail["type"]
    {
        let field = match detail["type"].as_str() {
            Some("reasoning.text") => Some("text"),
            Some("reasoning.summary") => Some("summary"),
            _ => None,
        };
        if let Some(field) = field {
            if let (Some(Value::String(text)), Some(delta)) =
                (last.get_mut(field), detail[field].as_str())
            {
                text.push_str(delta);
            }
            for field in ["id", "format", "index", "signature"] {
                let empty = last[field].is_null()
                    || (matches!(field, "format" | "signature") && last[field] == "");
                if empty
                    && let Some(value) = detail.get(field)
                    && (field != "signature"
                        || value.as_str().is_some_and(|value| !value.is_empty()))
                {
                    last[field] = value.clone();
                }
            }
            return;
        }
    }
    details.push(detail);
}

pub(super) fn resolve_reasoning_replay(
    thinking: &[&ThinkingContent],
    calls: &[&ToolCall],
) -> Option<ThinkingSignature> {
    let mut first_text_seen = false;
    let mut first_field = None;
    let mut latest_opaque = None;
    for block in thinking {
        let first_text = !first_text_seen && !block.thinking.trim().is_empty();
        first_text_seen |= first_text;
        match block.thinking_signature.as_deref().and_then(decode) {
            detail @ Some(ThinkingSignature::Details(_)) => return detail,
            opaque @ Some(ThinkingSignature::Opaque { .. }) => latest_opaque = opaque,
            field @ Some(ThinkingSignature::Field(_)) if first_text => first_field = field,
            _ => {}
        }
    }

    let legacy: Vec<_> = calls
        .iter()
        .filter_map(|call| {
            let signature = call
                .thought_signature
                .as_deref()
                .filter(|signature| signature.starts_with('{'))?;
            let detail: Value = serde_json::from_str(signature).ok()?;
            (is_valid_detail(&detail)
                && detail["type"] == "reasoning.encrypted"
                && detail["id"].as_str().is_some_and(|id| !id.is_empty())
                && detail["data"].as_str().is_some_and(|data| !data.is_empty()))
            .then_some(detail)
        })
        .collect();
    if legacy.is_empty() {
        latest_opaque.or(first_field)
    } else {
        Some(ThinkingSignature::Details(legacy))
    }
}
