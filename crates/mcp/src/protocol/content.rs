use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Number, Value};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Audience {
    User,
    Assistant,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct ContentAnnotations {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience: Option<Vec<Audience>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<f64>,
    #[serde(
        default,
        rename = "lastModified",
        skip_serializing_if = "Option::is_none"
    )]
    pub last_modified: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct TextContent {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<ContentAnnotations>,
    #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Map<String, Value>>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct ImageContent {
    pub data: String,
    #[serde(rename = "mimeType")]
    pub mime_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<ContentAnnotations>,
    #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Map<String, Value>>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct AudioContent {
    pub data: String,
    #[serde(rename = "mimeType")]
    pub mime_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<ContentAnnotations>,
    #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Map<String, Value>>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct ResourceLinkContent {
    pub uri: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, rename = "mimeType", skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<Number>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<ContentAnnotations>,
    #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Map<String, Value>>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct TextResourceContents {
    pub uri: String,
    #[serde(default, rename = "mimeType", skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    pub text: String,
    #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Map<String, Value>>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct BlobResourceContents {
    pub uri: String,
    #[serde(default, rename = "mimeType", skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    pub blob: String,
    #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Map<String, Value>>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(untagged)]
pub enum EmbeddedResource {
    Text(TextResourceContents),
    Blob(BlobResourceContents),
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct EmbeddedResourceContent {
    pub resource: EmbeddedResource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<ContentAnnotations>,
    #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Map<String, Value>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ContentBlock {
    Text(TextContent),
    Image(ImageContent),
    Audio(AudioContent),
    ResourceLink(ResourceLinkContent),
    Resource(EmbeddedResourceContent),
    Unknown(Value),
}

impl ContentBlock {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text(TextContent {
            text: text.into(),
            ..TextContent::default()
        })
    }

    pub fn to_value(&self) -> Value {
        fn tagged(kind: &str, value: impl Serialize) -> Value {
            let mut object = Map::new();
            object.insert("type".into(), Value::from(kind));
            if let Ok(Value::Object(fields)) = serde_json::to_value(value) {
                object.extend(fields);
            }
            Value::Object(object)
        }
        match self {
            Self::Text(block) => tagged("text", block),
            Self::Image(block) => tagged("image", block),
            Self::Audio(block) => tagged("audio", block),
            Self::ResourceLink(block) => tagged("resource_link", block),
            Self::Resource(block) => tagged("resource", block),
            Self::Unknown(value) => value.clone(),
        }
    }

    pub fn from_value(value: Value) -> Self {
        let kind = value.get("type").and_then(Value::as_str).map(str::to_owned);
        let parsed = match kind.as_deref() {
            Some("text") => serde_json::from_value(value.clone()).map(Self::Text).ok(),
            Some("image") => serde_json::from_value(value.clone()).map(Self::Image).ok(),
            Some("audio") => serde_json::from_value(value.clone()).map(Self::Audio).ok(),
            Some("resource_link") => serde_json::from_value(value.clone())
                .map(Self::ResourceLink)
                .ok(),
            Some("resource") => serde_json::from_value(value.clone())
                .map(Self::Resource)
                .ok(),
            _ => None,
        };
        parsed.unwrap_or(Self::Unknown(value))
    }
}

impl Serialize for ContentBlock {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_value().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ContentBlock {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        if !value.is_object() {
            return Err(D::Error::custom("content block must be an object"));
        }
        Ok(Self::from_value(value))
    }
}

fn keep_null<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct CallToolResult {
    #[serde(default)]
    pub content: Vec<ContentBlock>,
    /// Any JSON value, including arrays and `null` (MCP 2026-07-28; earlier revisions allowed only objects).
    #[serde(
        default,
        rename = "structuredContent",
        deserialize_with = "keep_null",
        skip_serializing_if = "Option::is_none"
    )]
    pub structured_content: Option<Value>,
    #[serde(default, rename = "isError", skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Map<String, Value>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Tool result content in the shape LLM APIs accept: text and base64 images.
#[derive(Clone, Debug, PartialEq)]
pub enum LlmContent {
    Text { text: String },
    Image { data: String, mime_type: String },
}

impl LlmContent {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text { text: text.into() }
    }

    pub fn to_value(&self) -> Value {
        match self {
            Self::Text { text } => serde_json::json!({"type": "text", "text": text}),
            Self::Image { data, mime_type } => {
                serde_json::json!({"type": "image", "data": data, "mimeType": mime_type})
            }
        }
    }
}

fn block_to_llm_content(block: &ContentBlock) -> LlmContent {
    match block {
        ContentBlock::Text(block) => LlmContent::text(block.text.clone()),
        ContentBlock::Image(block) => LlmContent::Image {
            data: block.data.clone(),
            mime_type: block.mime_type.clone(),
        },
        ContentBlock::Audio(block) => {
            LlmContent::text(format!("[audio {} omitted]", block.mime_type))
        }
        ContentBlock::ResourceLink(block) => {
            LlmContent::text(format!("{}: {}", block.name, block.uri))
        }
        ContentBlock::Resource(block) => match &block.resource {
            EmbeddedResource::Text(resource) => LlmContent::text(resource.text.clone()),
            EmbeddedResource::Blob(resource) => {
                if resource
                    .mime_type
                    .as_deref()
                    .is_some_and(|mime| mime.starts_with("image/"))
                {
                    LlmContent::Image {
                        data: resource.blob.clone(),
                        mime_type: resource.mime_type.clone().unwrap_or_default(),
                    }
                } else {
                    LlmContent::text(format!(
                        "[binary resource {} ({}) omitted]",
                        resource.uri,
                        resource.mime_type.as_deref().unwrap_or("unknown type")
                    ))
                }
            }
        },
        ContentBlock::Unknown(value) => {
            let kind = value
                .get("type")
                .map_or_else(|| "undefined".to_owned(), crate::js::js_string);
            LlmContent::text(format!("[unsupported MCP content {kind}]"))
        }
    }
}

/// Convert a tool result to text and image content for a model. Text and images pass through,
/// embedded text resources become text, embedded image resources become images, and other blocks
/// (audio, resource links, binary resources) become a short text placeholder. A result without
/// content blocks but with `structuredContent` becomes its JSON, since servers should, but do not
/// always, mirror structured results as text.
pub fn to_llm_content(result: &CallToolResult) -> Vec<LlmContent> {
    let mut content: Vec<LlmContent> = result.content.iter().map(block_to_llm_content).collect();
    if content.is_empty()
        && let Some(structured) = &result.structured_content
    {
        content.push(LlmContent::text(
            serde_json::to_string_pretty(structured).unwrap_or_default(),
        ));
    }
    content
}
