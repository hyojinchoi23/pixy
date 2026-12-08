use std::{error::Error, fmt, sync::Arc};

use indexmap::IndexMap;
use pixy_identity::product_env::{CacheRetention as EnvCacheRetention, ProductEnv};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub use crate::providers::compat_schema::OpenAICompletionsCompat;
pub use crate::utils::event_stream::{AssistantMessageEventStream, SharedAssistantMessage};

pub type JsonObject = Map<String, Value>;
pub type ProviderEnv = IndexMap<String, String>;
pub type ProviderHeaders = IndexMap<String, Option<String>>;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    pub id: String,
    pub name: String,
    pub api: String,
    pub provider: String,
    pub base_url: String,
    pub input: Vec<InputModality>,
    pub reasoning: bool,
    pub cost: ModelCost,
    pub context_window: i64,
    pub max_tokens: i64,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub headers: ProviderHeaders,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compat: Option<OpenAICompletionsCompat>,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub thinking_level_map: IndexMap<ThinkingLevel, Option<String>>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub sampling_params: JsonObject,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub sampling_params_by_thinking_level: IndexMap<ThinkingLevel, JsonObject>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub model_type: Option<ChatModelType>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_limits: Option<ModelInputLimits>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_cache: Option<ModelPromptCache>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatModelType {
    Chat,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelType {
    Chat,
    Image,
    Classifier,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelPromptCache {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub short: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub long: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelImageResizeOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_width: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_height: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jpeg_quality: Option<i64>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelImageInputLimits {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resize: Option<ModelImageResizeOptions>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_per_message: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_per_request: Option<i64>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInputLimits {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_request_bytes: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub images: Option<ModelImageInputLimits>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageOutputModality {
    Text,
    Image,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageModel {
    pub id: String,
    pub name: String,
    pub api: String,
    pub provider: String,
    pub base_url: String,
    pub input: Vec<InputModality>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_limits: Option<ModelInputLimits>,
    pub cost: ModelCost,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub headers: ProviderHeaders,
    pub output: Vec<ImageOutputModality>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClassifierModel {
    pub id: String,
    pub name: String,
    pub api: String,
    pub provider: String,
    pub base_url: String,
    pub input: Vec<InputModality>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_limits: Option<ModelInputLimits>,
    pub cost: ModelCost,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub headers: ProviderHeaders,
    pub context_window: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compat: Option<JsonObject>,
}

#[derive(Clone, Debug)]
pub enum AnyModel {
    Chat(Arc<Model>),
    Image(Arc<ImageModel>),
    Classifier(Arc<ClassifierModel>),
}

impl AnyModel {
    pub fn from_value(value: Value) -> Option<Self> {
        let model_type = match value.get("type") {
            None | Some(Value::Null) => ModelType::Chat,
            Some(declared) => serde_json::from_value(declared.clone()).ok()?,
        };
        match model_type {
            ModelType::Chat => serde_json::from_value(value)
                .ok()
                .map(|model| Self::Chat(Arc::new(model))),
            ModelType::Image => serde_json::from_value(value)
                .ok()
                .map(|model| Self::Image(Arc::new(model))),
            ModelType::Classifier => serde_json::from_value(value)
                .ok()
                .map(|model| Self::Classifier(Arc::new(model))),
        }
    }

    pub fn to_value(&self) -> Value {
        let (mut value, model_type) = match self {
            Self::Chat(model) => (serde_json::to_value(&**model), None),
            Self::Image(model) => (serde_json::to_value(&**model), Some("image")),
            Self::Classifier(model) => (serde_json::to_value(&**model), Some("classifier")),
        };
        let Ok(Value::Object(object)) = &mut value else {
            return Value::Null;
        };
        if let Some(model_type) = model_type {
            object.insert("type".into(), model_type.into());
        }
        value.unwrap_or(Value::Null)
    }

    pub fn model_type(&self) -> ModelType {
        match self {
            Self::Chat(_) => ModelType::Chat,
            Self::Image(_) => ModelType::Image,
            Self::Classifier(_) => ModelType::Classifier,
        }
    }

    pub fn id(&self) -> &str {
        match self {
            Self::Chat(model) => &model.id,
            Self::Image(model) => &model.id,
            Self::Classifier(model) => &model.id,
        }
    }

    pub fn provider(&self) -> &str {
        match self {
            Self::Chat(model) => &model.provider,
            Self::Image(model) => &model.provider,
            Self::Classifier(model) => &model.provider,
        }
    }

    pub fn api(&self) -> &str {
        match self {
            Self::Chat(model) => &model.api,
            Self::Image(model) => &model.api,
            Self::Classifier(model) => &model.api,
        }
    }

    pub fn base_url(&self) -> &str {
        match self {
            Self::Chat(model) => &model.base_url,
            Self::Image(model) => &model.base_url,
            Self::Classifier(model) => &model.base_url,
        }
    }

    pub fn cost(&self) -> &ModelCost {
        match self {
            Self::Chat(model) => &model.cost,
            Self::Image(model) => &model.cost,
            Self::Classifier(model) => &model.cost,
        }
    }

    pub fn headers(&self) -> &ProviderHeaders {
        match self {
            Self::Chat(model) => &model.headers,
            Self::Image(model) => &model.headers,
            Self::Classifier(model) => &model.headers,
        }
    }

    pub fn with_provider(&self, provider: &str) -> Self {
        match self {
            Self::Chat(model) => Self::Chat(Arc::new(Model {
                provider: provider.into(),
                ..(**model).clone()
            })),
            Self::Image(model) => Self::Image(Arc::new(ImageModel {
                provider: provider.into(),
                ..(**model).clone()
            })),
            Self::Classifier(model) => Self::Classifier(Arc::new(ClassifierModel {
                provider: provider.into(),
                ..(**model).clone()
            })),
        }
    }

    pub fn with_base_url(&self, base_url: &str) -> Self {
        match self {
            Self::Chat(model) => Self::Chat(Arc::new(Model {
                base_url: base_url.into(),
                ..(**model).clone()
            })),
            Self::Image(model) => Self::Image(Arc::new(ImageModel {
                base_url: base_url.into(),
                ..(**model).clone()
            })),
            Self::Classifier(model) => Self::Classifier(Arc::new(ClassifierModel {
                base_url: base_url.into(),
                ..(**model).clone()
            })),
        }
    }
}

impl Serialize for AnyModel {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_value().serialize(serializer)
    }
}

macro_rules! wire_enum {
    (
        $(#[$enum_attr:meta])*
        pub enum $name:ident {
            $($(#[$variant_attr:meta])* $variant:ident => $wire:literal),+ $(,)?
        }
    ) => {
        $(#[$enum_attr])*
        pub enum $name {
            $(
                $(#[$variant_attr])*
                #[serde(rename = $wire)]
                $variant,
            )+
        }

        impl $name {
            pub const VARIANTS: [Self; [$($wire),+].len()] = [$(Self::$variant),+];
            pub const WIRE_NAMES: [&'static str; Self::VARIANTS.len()] =
                [$(Self::$variant.wire_name()),+];

            pub const fn wire_name(self) -> &'static str {
                match self {
                    $(Self::$variant => $wire),+
                }
            }
        }
    };
}

wire_enum! {
    #[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
    pub enum InputModality {
        Text => "text",
        Image => "image",
    }
}

wire_enum! {
    #[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
    pub enum ThinkingLevel {
        Off => "off",
        Minimal => "minimal",
        Low => "low",
        Medium => "medium",
        High => "high",
        Xhigh => "xhigh",
        Max => "max",
    }
}

wire_enum! {
    #[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
    pub enum CacheRetention {
        None => "none",
        #[default]
        Short => "short",
        Long => "long",
    }
}

impl CacheRetention {
    pub(crate) fn from_env(env: &ProviderEnv) -> Option<Self> {
        Self::from_lookup(|name| env.get(name))
    }

    fn from_lookup<V: AsRef<str>>(lookup: impl Fn(&str) -> Option<V>) -> Option<Self> {
        ProductEnv::from_lookup(lookup)
            .cache_retention()
            .map(|EnvCacheRetention::Long| Self::Long)
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCostRates {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCost {
    #[serde(flatten)]
    pub rates: ModelCostRates,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_output: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tiers: Vec<ModelCostTier>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCostTier {
    pub input_tokens_above: i64,
    #[serde(flatten)]
    pub rates: ModelCostRates,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageCost {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    pub total: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_from_provider: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    pub cache_write: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_output: Option<i64>,
    pub total_tokens: i64,
    pub cost: UsageCost,
    #[serde(rename = "cacheWrite1h", skip_serializing_if = "Option::is_none")]
    pub cache_write_1h: Option<i64>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum StopReason {
    #[default]
    Pending,
    Stop,
    Length,
    ToolUse,
    Error,
    Aborted,
    Deferred,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TextContent {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_signature: Option<String>,
}

impl From<&str> for TextContent {
    fn from(text: &str) -> Self {
        Self {
            text: text.into(),
            text_signature: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThinkingContent {
    pub thinking: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_signature: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redacted: Option<bool>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageContent {
    pub data: String,
    pub mime_type: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thought_signature: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arguments_error: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum AssistantContent {
    Text(TextContent),
    Thinking(ThinkingContent),
    ToolCall(ToolCall),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum InputContent {
    Text(TextContent),
    Image(ImageContent),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub enum Content {
    Text(String),
    Blocks(Vec<InputContent>),
}

impl Default for Content {
    fn default() -> Self {
        Self::Blocks(Vec::new())
    }
}

fn content_or_empty<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemMessage {
    #[serde(default, deserialize_with = "content_or_empty")]
    pub content: Content,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub sections: IndexMap<String, Option<String>>,
    pub timestamp: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools_added: Vec<Arc<Tool>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools_removed: Vec<ToolReference>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UserMessage {
    #[serde(default, deserialize_with = "content_or_empty")]
    pub content: Content,
    pub timestamp: i64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub host_context: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssistantMessage {
    #[serde(default, deserialize_with = "content_or_empty")]
    pub content: Vec<AssistantContent>,
    pub api: String,
    pub provider: String,
    pub model: String,
    pub usage: Usage,
    pub stop_reason: StopReason,
    pub timestamp: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_stop_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(skip)]
    pub error_info: Option<Box<StreamErrorInfo>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(flatten)]
    pub metadata: JsonObject,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolResultMessage {
    pub tool_call_id: String,
    pub tool_name: String,
    #[serde(default, deserialize_with = "content_or_empty")]
    pub content: Vec<InputContent>,
    pub is_error: bool,
    pub timestamp: i64,
    #[serde(flatten)]
    pub metadata: JsonObject,
}

impl Serialize for ToolResultMessage {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;

        const LEADING: [&str; 2] = ["details", "usage"];
        const DURATION: &str = "durationMs";
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("toolCallId", &self.tool_call_id)?;
        map.serialize_entry("toolName", &self.tool_name)?;
        map.serialize_entry("content", &self.content)?;
        for key in LEADING {
            if let Some(value) = self.metadata.get(key) {
                map.serialize_entry(key, value)?;
            }
        }
        map.serialize_entry("isError", &self.is_error)?;
        if let Some(value) = self.metadata.get(DURATION) {
            map.serialize_entry(DURATION, value)?;
        }
        map.serialize_entry("timestamp", &self.timestamp)?;
        for (key, value) in &self.metadata {
            if !LEADING.contains(&key.as_str()) && key != DURATION {
                map.serialize_entry(key, value)?;
            }
        }
        map.end()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "role", rename_all = "camelCase")]
pub enum Message {
    System(Arc<SystemMessage>),
    User(Arc<UserMessage>),
    Developer(Arc<UserMessage>),
    Assistant(Arc<AssistantMessage>),
    ToolResult(Arc<ToolResultMessage>),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Tool {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub constrained_sampling: Option<ConstrainedSampling>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub enum ConstrainedSampling {
    Config(ConstrainedSamplingConfig),
    Flag(bool),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ConstrainedSamplingConfig {
    JsonSchema { strict: StrictSampling },
    Grammar { variants: GrammarVariants },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StrictSampling {
    Prefer,
    Require,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct GrammarVariants {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub openai_lark: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub openai_regex: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ToolReference {
    pub name: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Context {
    pub messages: Vec<Message>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<Arc<Tool>>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct TranscriptContext {
    pub messages: Vec<Message>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum AssistantMessageEvent {
    Start {
        partial: SharedAssistantMessage,
    },
    TextStart {
        content_index: usize,
        partial: SharedAssistantMessage,
    },
    TextDelta {
        content_index: usize,
        delta: String,
        partial: SharedAssistantMessage,
    },
    TextEnd {
        content_index: usize,
        content: String,
        partial: SharedAssistantMessage,
    },
    ThinkingStart {
        content_index: usize,
        partial: SharedAssistantMessage,
    },
    ThinkingDelta {
        content_index: usize,
        delta: String,
        partial: SharedAssistantMessage,
    },
    ThinkingEnd {
        content_index: usize,
        content: String,
        partial: SharedAssistantMessage,
    },
    #[serde(rename = "toolcall_start")]
    ToolCallStart {
        content_index: usize,
        partial: SharedAssistantMessage,
    },
    #[serde(rename = "toolcall_delta")]
    ToolCallDelta {
        content_index: usize,
        delta: String,
        partial: SharedAssistantMessage,
    },
    #[serde(rename = "toolcall_end")]
    ToolCallEnd {
        content_index: usize,
        tool_call: AssistantContent,
        partial: SharedAssistantMessage,
    },
    Done {
        reason: StopReason,
        message: SharedAssistantMessage,
    },
    Error {
        reason: StopReason,
        error: SharedAssistantMessage,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RequestAuthErrorKind {
    MissingResolvedKey,
    ProviderNotConfigured,
    UnknownProvider,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct StreamError {
    pub name: String,
    pub message: String,
    #[serde(skip)]
    pub error_info: Option<Box<StreamErrorInfo>>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum StreamErrorKind {
    #[default]
    Other,
    Aborted,
    Quota,
    Connection,
    Timeout,
    Interrupted,
    Retryable,
    Throttled,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum HttpErrorDisplay {
    #[default]
    Hidden,
    Status,
    SdkStatus,
    Bodyless,
    ApiPrefix,
    Embedded,
}

#[derive(Clone, Debug, Default)]
pub struct StreamErrorInfo {
    pub(crate) kind: StreamErrorKind,
    pub(crate) status: Option<u16>,
    pub(crate) status_display: HttpErrorDisplay,
    pub(crate) http_prefix: Option<String>,
    pub(crate) provider_code: Option<String>,
    pub(crate) detail: Option<String>,
    pub(crate) prefixed: bool,
    pub(crate) quota_reset_minutes: Option<f64>,
    pub(crate) connection_cause: Option<Arc<dyn Error + Send + Sync>>,
    pub request_auth_error: Option<RequestAuthErrorKind>,
}

impl StreamErrorInfo {
    pub(crate) fn external_detail(&self) -> &str {
        self.detail
            .as_deref()
            .or(self.provider_code.as_deref())
            .unwrap_or_default()
    }
}

impl StreamError {
    pub fn new(message: impl Into<String>) -> Self {
        Self::named("Error", message)
    }

    pub fn with_request_auth_error(mut self, kind: RequestAuthErrorKind) -> Self {
        self.error_info
            .get_or_insert_with(Box::default)
            .request_auth_error = Some(kind);
        self
    }

    pub(crate) fn named(name: &str, message: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            message: message.into(),
            error_info: None,
        }
    }

    pub(crate) fn with_kind(mut self, kind: StreamErrorKind) -> Self {
        self.error_info.get_or_insert_with(Box::default).kind = kind;
        self
    }

    pub(crate) fn with_info(mut self, info: StreamErrorInfo) -> Self {
        self.error_info = Some(Box::new(info));
        self
    }

    pub(crate) fn with_provider_stop(self, reason: &str, retryable_prefixes: &[&str]) -> Self {
        let retryable = retryable_prefixes.iter().any(|prefix| {
            reason
                .get(..prefix.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
        });
        self.with_info(StreamErrorInfo {
            kind: if retryable {
                StreamErrorKind::Retryable
            } else {
                StreamErrorKind::Other
            },
            provider_code: Some(reason.into()),
            prefixed: true,
            ..StreamErrorInfo::default()
        })
    }

    pub(crate) fn kind(&self) -> StreamErrorKind {
        self.error_info
            .as_ref()
            .map_or_else(StreamErrorKind::default, |info| info.kind)
    }

    pub fn from_connection_cause(
        error: impl Into<Box<dyn Error + Send + Sync>>,
        detail_depth: usize,
    ) -> Self {
        let error = error.into();
        let mut detail: &dyn Error = error.as_ref();
        for _ in 0..detail_depth {
            let Some(source) = detail.source() else {
                break;
            };
            detail = source;
        }
        let detail = detail.to_string();
        Self::named("APIConnectionError", format!("Connection error.: {detail}")).with_info(
            StreamErrorInfo {
                kind: StreamErrorKind::Connection,
                detail: Some(detail),
                prefixed: true,
                connection_cause: Some(Arc::from(error)),
                ..StreamErrorInfo::default()
            },
        )
    }

    pub fn connection_detail(&self) -> &str {
        self.error_info
            .as_deref()
            .filter(|info| info.connection_cause.is_some())
            .and_then(|info| info.detail.as_deref())
            .unwrap_or(&self.message)
    }
}

impl fmt::Debug for StreamError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StreamError")
            .field("name", &self.name)
            .field("message", &self.message)
            .finish()
    }
}

impl fmt::Display for StreamError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl Error for StreamError {}

pub trait StreamHooks: Send + Sync {
    fn on_request_payload<'a>(
        &'a self,
        _payload: &'a mut Value,
        _model: &'a AnyModel,
    ) -> futures::future::BoxFuture<'a, Result<(), StreamError>> {
        Box::pin(async { Ok(()) })
    }

    fn on_request_response<'a>(
        &'a self,
        _response: &'a crate::utils::http::HttpResponseInfo,
        _model: &'a AnyModel,
    ) -> futures::future::BoxFuture<'a, Result<(), StreamError>> {
        Box::pin(async { Ok(()) })
    }

    fn on_payload<'a>(
        &'a self,
        _payload: &'a mut Value,
        _model: &'a Model,
    ) -> futures::future::BoxFuture<'a, Result<(), StreamError>> {
        Box::pin(async { Ok(()) })
    }

    fn on_response<'a>(
        &'a self,
        _response: &'a crate::utils::http::HttpResponseInfo,
        _model: &'a Model,
    ) -> futures::future::BoxFuture<'a, Result<(), StreamError>> {
        Box::pin(async { Ok(()) })
    }

    fn on_provider_stream_event<'a>(
        &'a self,
        _event: &'a Value,
        _model: &'a Model,
    ) -> futures::future::BoxFuture<'a, Result<(), StreamError>> {
        Box::pin(async { Ok(()) })
    }
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct StreamOptions {
    pub api_key: Option<String>,
    pub headers: ProviderHeaders,
    pub identity: crate::utils::identity::ClientIdentity,
    pub session_id: Option<String>,
    pub disable_continuation: bool,
    #[serde(skip)]
    pub session_resources: Option<Arc<crate::session_resources::SessionResources>>,
    pub metadata: JsonObject,
    pub cache_retention: Option<CacheRetention>,
    pub max_tokens: Option<i64>,
    pub temperature: Option<f64>,
    pub sampling_params: JsonObject,
    pub timeout_ms: Option<u64>,
    pub websocket_connect_timeout_ms: Option<f64>,
    pub transport: Option<String>,
    pub max_retries: u32,
    pub max_retry_delay_ms: Option<u64>,
    pub deferred: Option<DeferredRequest>,
    pub env: ProviderEnv,
    #[serde(skip)]
    pub session_env: ProviderEnv,
    #[serde(skip)]
    pub working_dir: Option<std::path::PathBuf>,
    #[serde(skip)]
    pub spawn_env: Option<Arc<Vec<(String, String)>>>,
    #[serde(skip)]
    pub signal: Option<tokio_util::sync::CancellationToken>,
    #[serde(skip)]
    pub auth: Option<Arc<crate::models::Models>>,
    #[serde(skip)]
    pub fetch: Option<Arc<dyn crate::utils::http::Fetch>>,
    #[serde(skip)]
    pub http: Option<crate::utils::http::HttpConfig>,
    #[serde(skip)]
    pub extra_ca: Arc<crate::utils::http::ExtraCa>,
    #[serde(skip)]
    pub hooks: Option<Arc<dyn StreamHooks>>,
    #[serde(skip)]
    pub telemetry: Option<pixy_telemetry::SpanHandle>,
}

impl StreamOptions {
    pub fn apply_cache_retention_default(&mut self, context: &dyn crate::auth::types::AuthContext) {
        self.cache_retention = self.cache_retention.or_else(|| {
            CacheRetention::from_lookup(|name| {
                crate::env_api_keys::provider_env_value(context, &self.env, name)
            })
        });
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DeferredHandle {
    pub provider: String,
    pub model_id: String,
    pub api: String,
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poll_after_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

#[derive(Clone, Default)]
pub struct DeferredFetchOptions {
    pub stream: StreamOptions,
    pub wait: Option<u64>,
}

pub type DeferredCancelOptions = StreamOptions;

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum DeferredRequest {
    Flag(bool),
    Window {
        #[serde(default)]
        window: Option<String>,
    },
}

impl DeferredRequest {
    pub fn is_requested(&self) -> bool {
        !matches!(self, Self::Flag(false))
    }
}

impl AssistantMessage {
    pub(crate) fn set_error(&mut self, error: StreamError) {
        self.error_message = Some(error.message);
        self.error_info = error.error_info;
    }

    pub(crate) fn stream_error(&self, fallback: &str) -> StreamError {
        let mut error = StreamError::new(self.error_message.as_deref().unwrap_or(fallback));
        error.error_info = self.error_info.clone();
        error
    }

    pub fn deferred(&self) -> Option<DeferredHandle> {
        serde_json::from_value(self.metadata.get("deferred")?.clone()).ok()
    }

    pub fn set_deferred(&mut self, handle: &DeferredHandle) {
        if let Ok(value) = serde_json::to_value(handle) {
            self.metadata.insert("deferred".into(), value);
        }
    }
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SimpleStreamOptions {
    #[serde(flatten)]
    pub stream: StreamOptions,
    pub tool_choice: Option<Value>,
    pub reasoning: Option<ThinkingLevel>,
    pub thinking_budgets: IndexMap<ThinkingLevel, i64>,
}

pub type ImagesInputContent = InputContent;
pub type ImagesOutputContent = InputContent;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ImagesContext {
    pub input: Vec<ImagesInputContent>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum OneShotStopReason {
    #[default]
    Stop,
    Error,
    Aborted,
}

pub type ImagesStopReason = OneShotStopReason;
pub type ClassifierStopReason = OneShotStopReason;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssistantImages {
    pub api: String,
    pub provider: String,
    pub model: String,
    pub output: Vec<ImagesOutputContent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    pub stop_reason: ImagesStopReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    pub timestamp: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ClassifierBoolCriteria {
    pub r#true: String,
    pub r#false: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ClassifierQuestion {
    Choice {
        instructions: String,
        criteria: IndexMap<String, String>,
    },
    Score {
        instructions: String,
        criteria: Vec<String>,
    },
    Bool {
        instructions: String,
        criteria: ClassifierBoolCriteria,
    },
}

impl ClassifierQuestion {
    pub fn instructions(&self) -> &str {
        match self {
            Self::Choice { instructions, .. }
            | Self::Score { instructions, .. }
            | Self::Bool { instructions, .. } => instructions,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ClassifierContext {
    pub state: JsonObject,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<Vec<ImageContent>>,
    pub questions: IndexMap<String, ClassifierQuestion>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ClassifierAnswer {
    Choice {
        choice: String,
        probabilities: IndexMap<String, f64>,
        confidence: f64,
    },
    Score {
        score: f64,
        confidence: f64,
    },
    Bool {
        probability: f64,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClassifierResult {
    pub api: String,
    pub provider: String,
    pub model: String,
    pub answers: IndexMap<String, ClassifierAnswer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_id: Option<String>,
    pub stop_reason: ClassifierStopReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    pub timestamp: i64,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ClassifierOptions {
    #[serde(flatten)]
    pub stream: StreamOptions,
    pub max_retries: Option<u32>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ImagesOptions {
    #[serde(flatten)]
    pub stream: StreamOptions,
    pub aspect_ratio: Option<String>,
    pub size: Option<String>,
    pub metadata: Option<JsonObject>,
    pub max_retries: Option<u32>,
}
