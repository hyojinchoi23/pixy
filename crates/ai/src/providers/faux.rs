use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use futures::future::BoxFuture;
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use crate::{
    auth::types::{
        ApiKeyAuth, ApiKeyCredential, AuthContext, AuthFuture, AuthResult, ModelAuth, ProviderAuth,
    },
    models::{
        ApiStreamOptions, CreateProviderOptions, Provider, ProviderApis, ProviderStreams,
        create_provider,
    },
    types::{
        AnyModel, AssistantContent, AssistantMessage, AssistantMessageEvent,
        AssistantMessageEventStream, CacheRetention, Content, DeferredCancelOptions,
        DeferredFetchOptions, DeferredHandle, DeferredRequest, ImageContent, InputContent,
        InputModality, Message, Model, ModelCostRates, ModelInputLimits, SharedAssistantMessage,
        SimpleStreamOptions, StopReason, StreamError, StreamOptions, TextContent, ThinkingContent,
        ToolCall, ToolResultMessage, TranscriptContext, Usage,
    },
    utils::{
        event_stream::{EventSender, now_ms},
        get_system_message_text,
        http::HttpResponseInfo,
        streaming_json::ToolCallArgumentsStream,
    },
};

const DEFAULT_API: &str = "faux";
const DEFAULT_PROVIDER: &str = "faux";
const DEFAULT_MODEL_ID: &str = "faux-1";
const DEFAULT_MODEL_NAME: &str = "Faux Model";
const DEFAULT_BASE_URL: &str = "http://localhost:0";
const DEFAULT_MIN_TOKEN_SIZE: usize = 3;
const DEFAULT_MAX_TOKEN_SIZE: usize = 5;

#[derive(Clone, Debug, Default)]
pub struct FauxModelDefinition {
    pub id: String,
    pub name: Option<String>,
    pub reasoning: Option<bool>,
    pub input: Option<Vec<InputModality>>,
    pub input_limits: Option<ModelInputLimits>,
    pub cost: Option<ModelCostRates>,
    pub context_window: Option<i64>,
    pub max_tokens: Option<i64>,
}

pub type FauxContentBlock = AssistantContent;

pub fn faux_text(text: impl Into<String>) -> FauxContentBlock {
    AssistantContent::Text(TextContent {
        text: text.into(),
        text_signature: None,
    })
}

pub fn faux_thinking(thinking: impl Into<String>) -> FauxContentBlock {
    AssistantContent::Thinking(ThinkingContent {
        thinking: thinking.into(),
        thinking_signature: None,
        redacted: None,
    })
}

pub fn faux_tool_call(
    name: impl Into<String>,
    arguments: Value,
    id: Option<String>,
) -> FauxContentBlock {
    AssistantContent::ToolCall(ToolCall {
        id: id.unwrap_or_else(|| random_id("tool")),
        name: name.into(),
        arguments,
        thought_signature: None,
        namespace: None,
        arguments_error: None,
    })
}

#[derive(Clone, Debug)]
pub struct FauxContent(pub Vec<FauxContentBlock>);

impl From<&str> for FauxContent {
    fn from(text: &str) -> Self {
        Self(vec![faux_text(text)])
    }
}

impl From<String> for FauxContent {
    fn from(text: String) -> Self {
        Self(vec![faux_text(text)])
    }
}

impl From<FauxContentBlock> for FauxContent {
    fn from(block: FauxContentBlock) -> Self {
        Self(vec![block])
    }
}

impl From<Vec<FauxContentBlock>> for FauxContent {
    fn from(blocks: Vec<FauxContentBlock>) -> Self {
        Self(blocks)
    }
}

#[derive(Clone, Debug, Default)]
pub struct FauxAssistantMessageOptions {
    pub stop_reason: Option<StopReason>,
    pub deferred: Option<DeferredHandle>,
    pub error_message: Option<String>,
    pub response_id: Option<String>,
    pub timestamp: Option<i64>,
}

pub fn faux_assistant_message(
    content: impl Into<FauxContent>,
    options: FauxAssistantMessageOptions,
) -> AssistantMessage {
    let mut message = AssistantMessage {
        content: content.into().0,
        api: DEFAULT_API.into(),
        provider: DEFAULT_PROVIDER.into(),
        model: DEFAULT_MODEL_ID.into(),
        usage: Usage::default(),
        stop_reason: options.stop_reason.unwrap_or(StopReason::Stop),
        timestamp: options.timestamp.unwrap_or_else(now_ms),
        response_model: None,
        response_id: options.response_id,
        raw_stop_reason: None,
        error_message: options.error_message,
        error_info: None,
        duration_ms: None,
        metadata: Map::new(),
    };
    if let Some(handle) = &options.deferred {
        message.set_deferred(handle);
    }
    message
}

#[derive(Clone, Debug, Default)]
pub struct FauxProviderState {
    pub call_count: usize,
    pub deferred_fetch_count: usize,
    pub cancelled_deferred: Vec<DeferredHandle>,
}

#[derive(Clone)]
pub struct FauxRequest {
    pub context: TranscriptContext,
    pub options: SimpleStreamOptions,
    pub state: FauxProviderState,
    pub model: Arc<Model>,
}

pub type FauxResponseFactory = Arc<
    dyn Fn(FauxRequest) -> BoxFuture<'static, Result<AssistantMessage, StreamError>> + Send + Sync,
>;

#[derive(Clone)]
pub enum FauxResponseStep {
    Message(Box<AssistantMessage>),
    Factory(FauxResponseFactory),
}

impl From<AssistantMessage> for FauxResponseStep {
    fn from(message: AssistantMessage) -> Self {
        Self::Message(Box::new(message))
    }
}

#[derive(Clone, Debug, Default)]
pub struct FauxDeferredOptions {
    pub pending_fetches: usize,
    pub poll_after_ms: Option<u64>,
}

#[derive(Clone, Debug, Default)]
pub struct RegisterFauxProviderOptions {
    pub deferred: Option<FauxDeferredOptions>,
    pub api: Option<String>,
    pub provider: Option<String>,
    pub models: Vec<FauxModelDefinition>,
    pub tokens_per_second: Option<f64>,
    pub token_size_min: Option<usize>,
    pub token_size_max: Option<usize>,
}

fn estimate_tokens(text: &str) -> i64 {
    js_len(text).div_ceil(4) as i64
}

fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn to_base36(mut value: u64) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if value == 0 {
        return "0".into();
    }
    let mut digits = Vec::new();
    while value > 0 {
        digits.push(DIGITS[(value % 36) as usize]);
        value /= 36;
    }
    digits.reverse();
    String::from_utf8_lossy(&digits).into_owned()
}

fn random_id(prefix: &str) -> String {
    format!("{prefix}:{}:{}", now_ms(), to_base36(rand::random::<u64>()))
}

fn block_to_text(block: &InputContent) -> String {
    match block {
        InputContent::Text(text) => text.text.clone(),
        InputContent::Image(ImageContent { data, mime_type }) => {
            format!("[image:{mime_type}:{}]", js_len(data))
        }
    }
}

fn content_to_text(content: &Content) -> String {
    match content {
        Content::Text(text) => text.clone(),
        Content::Blocks(blocks) => blocks
            .iter()
            .map(block_to_text)
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

fn assistant_content_to_text(content: &[AssistantContent]) -> String {
    content
        .iter()
        .map(|block| match block {
            AssistantContent::Text(text) => text.text.clone(),
            AssistantContent::Thinking(thinking) => thinking.thinking.clone(),
            AssistantContent::ToolCall(call) => format!("{}:{}", call.name, call.arguments),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn tool_result_to_text(message: &ToolResultMessage) -> String {
    std::iter::once(message.tool_name.clone())
        .chain(message.content.iter().map(block_to_text))
        .collect::<Vec<_>>()
        .join("\n")
}

fn message_to_text(message: &Message) -> String {
    match message {
        Message::System(message) => {
            std::iter::once(get_system_message_text(message))
                .chain(message.tools_removed.iter().map(|tool| {
                    format!("tool-:{}", serde_json::to_string(tool).unwrap_or_default())
                }))
                .chain(message.tools_added.iter().map(|tool| {
                    format!("tool+:{}", serde_json::to_string(tool).unwrap_or_default())
                }))
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        }
        Message::User(message) | Message::Developer(message) => content_to_text(&message.content),
        Message::Assistant(message) => assistant_content_to_text(&message.content),
        Message::ToolResult(message) => tool_result_to_text(message),
    }
}

fn role_of(message: &Message) -> &'static str {
    match message {
        Message::System(_) => "system",
        Message::User(_) => "user",
        Message::Developer(_) => "developer",
        Message::Assistant(_) => "assistant",
        Message::ToolResult(_) => "toolResult",
    }
}

fn joined_length(messages: &[String], count: usize) -> usize {
    let separators = if count > 0 { (count - 1) * 2 } else { 0 };
    separators
        + messages
            .iter()
            .take(count)
            .map(|message| js_len(message))
            .sum::<usize>()
}

fn common_prefix_length(a: &str, b: &str) -> usize {
    a.encode_utf16()
        .zip(b.encode_utf16())
        .take_while(|(left, right)| left == right)
        .count()
}

fn common_prompt_prefix_length(previous: &[String], current: &[String]) -> usize {
    let mut index = 0;
    while index < previous.len() && index < current.len() && previous[index] == current[index] {
        index += 1;
    }
    let rest = |messages: &[String]| {
        if index == messages.len() {
            String::new()
        } else {
            format!(
                "{}{}",
                if index > 0 { "\n\n" } else { "" },
                messages[index..].join("\n\n")
            )
        }
    };
    joined_length(previous, index) + common_prefix_length(&rest(previous), &rest(current))
}

type PromptCache = HashMap<String, Vec<String>>;

fn with_usage_estimate(
    mut message: AssistantMessage,
    context: &TranscriptContext,
    options: &StreamOptions,
    prompt_cache: &mut PromptCache,
) -> AssistantMessage {
    let prompt: Vec<String> = context
        .messages
        .iter()
        .map(|message| format!("{}:{}", role_of(message), message_to_text(message)))
        .collect();
    let prompt_tokens = joined_length(&prompt, prompt.len()).div_ceil(4) as i64;
    let output_tokens = estimate_tokens(&assistant_content_to_text(&message.content));
    let mut input = prompt_tokens;
    let mut cache_read = 0;
    let mut cache_write = 0;
    if let Some(session_id) = options.session_id.as_deref().filter(|id| !id.is_empty())
        && options.cache_retention != Some(CacheRetention::None)
    {
        match prompt_cache.get(session_id) {
            Some(previous) => {
                let cached_chars = common_prompt_prefix_length(previous, &prompt);
                cache_read = cached_chars.div_ceil(4) as i64;
                cache_write = (prompt_tokens - cache_read).max(0);
            }
            None => cache_write = prompt_tokens,
        }
        input = 0;
        prompt_cache.insert(session_id.into(), prompt);
    }
    message.usage = Usage {
        input,
        output: output_tokens,
        cache_read,
        cache_write,
        total_tokens: input + output_tokens + cache_read + cache_write,
        ..Usage::default()
    };
    message
}

fn split_string_by_token_size(text: &str, min: usize, max: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut chunks = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let token_size = rand::random_range(min..=max);
        let char_size = (token_size * 4).max(1);
        let end = (index + char_size).min(chars.len());
        chunks.push(chars[index..end].iter().collect());
        index = end;
    }
    if chunks.is_empty() {
        chunks.push(String::new());
    }
    chunks
}

fn clone_message(
    mut message: AssistantMessage,
    api: &str,
    provider: &str,
    model_id: &str,
) -> AssistantMessage {
    message.api = api.into();
    message.provider = provider.into();
    message.model = model_id.into();
    message
}

fn create_error_message(
    error: &str,
    api: &str,
    provider: &str,
    model_id: &str,
) -> AssistantMessage {
    let mut message = faux_assistant_message(
        Vec::<FauxContentBlock>::new(),
        FauxAssistantMessageOptions {
            stop_reason: Some(StopReason::Error),
            error_message: Some(error.into()),
            ..Default::default()
        },
    );
    message.api = api.into();
    message.provider = provider.into();
    message.model = model_id.into();
    message
}

fn create_deferred_message(model: &Model, handle: &DeferredHandle) -> AssistantMessage {
    let mut message = faux_assistant_message(
        Vec::<FauxContentBlock>::new(),
        FauxAssistantMessageOptions {
            stop_reason: Some(StopReason::Deferred),
            ..Default::default()
        },
    );
    message.api = model.api.clone();
    message.provider = model.provider.clone();
    message.model = model.id.clone();
    message.set_deferred(handle);
    message
}

fn create_aborted_message(partial: &SharedAssistantMessage) -> AssistantMessage {
    let mut aborted = partial.read(AssistantMessage::clone);
    aborted.stop_reason = StopReason::Aborted;
    aborted.error_message = Some("Request was aborted".into());
    aborted.timestamp = now_ms();
    aborted
}

async fn schedule_chunk(chunk: &str, tokens_per_second: Option<f64>) {
    match tokens_per_second.filter(|rate| *rate > 0.0) {
        Some(rate) => {
            let delay = estimate_tokens(chunk) as f64 / rate;
            tokio::time::sleep(Duration::from_secs_f64(delay)).await;
        }
        None => tokio::task::yield_now().await,
    }
}

struct Pacing {
    min_token_size: usize,
    max_token_size: usize,
    tokens_per_second: Option<f64>,
    signal: Option<CancellationToken>,
}

impl Pacing {
    fn aborted(&self) -> bool {
        self.signal
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
    }
}

fn finish_aborted(sender: EventSender, partial: &SharedAssistantMessage) {
    let aborted = SharedAssistantMessage::new(create_aborted_message(partial));
    sender.finish(
        AssistantMessageEvent::Error {
            reason: StopReason::Aborted,
            error: aborted.clone(),
        },
        aborted,
    );
}

async fn stream_with_deltas(
    sender: EventSender,
    message: AssistantMessage,
    pacing: Pacing,
) -> Result<(), (EventSender, StreamError)> {
    let mut seed = message.clone();
    seed.content = Vec::new();
    seed.stop_reason = StopReason::Pending;
    let partial = SharedAssistantMessage::new(seed);
    if pacing.aborted() {
        finish_aborted(sender, &partial);
        return Ok(());
    }
    sender.push(AssistantMessageEvent::Start {
        partial: partial.clone(),
    });
    for (index, block) in message.content.iter().enumerate() {
        if pacing.aborted() {
            finish_aborted(sender, &partial);
            return Ok(());
        }
        match block {
            AssistantContent::Thinking(thinking) => {
                partial.update(|message| message.content.push(faux_thinking("")));
                sender.push(AssistantMessageEvent::ThinkingStart {
                    content_index: index,
                    partial: partial.clone(),
                });
                for chunk in split_string_by_token_size(
                    &thinking.thinking,
                    pacing.min_token_size,
                    pacing.max_token_size,
                ) {
                    schedule_chunk(&chunk, pacing.tokens_per_second).await;
                    if pacing.aborted() {
                        finish_aborted(sender, &partial);
                        return Ok(());
                    }
                    partial.update(|message| {
                        if let Some(AssistantContent::Thinking(current)) =
                            message.content.get_mut(index)
                        {
                            current.thinking.push_str(&chunk);
                        }
                    });
                    sender.push(AssistantMessageEvent::ThinkingDelta {
                        content_index: index,
                        delta: chunk,
                        partial: partial.clone(),
                    });
                }
                sender.push(AssistantMessageEvent::ThinkingEnd {
                    content_index: index,
                    content: thinking.thinking.clone(),
                    partial: partial.clone(),
                });
            }
            AssistantContent::Text(text) => {
                partial.update(|message| message.content.push(faux_text("")));
                sender.push(AssistantMessageEvent::TextStart {
                    content_index: index,
                    partial: partial.clone(),
                });
                for chunk in split_string_by_token_size(
                    &text.text,
                    pacing.min_token_size,
                    pacing.max_token_size,
                ) {
                    schedule_chunk(&chunk, pacing.tokens_per_second).await;
                    if pacing.aborted() {
                        finish_aborted(sender, &partial);
                        return Ok(());
                    }
                    partial.update(|message| {
                        if let Some(AssistantContent::Text(current)) =
                            message.content.get_mut(index)
                        {
                            current.text.push_str(&chunk);
                        }
                    });
                    sender.push(AssistantMessageEvent::TextDelta {
                        content_index: index,
                        delta: chunk,
                        partial: partial.clone(),
                    });
                }
                sender.push(AssistantMessageEvent::TextEnd {
                    content_index: index,
                    content: text.text.clone(),
                    partial: partial.clone(),
                });
            }
            AssistantContent::ToolCall(call) => {
                partial.update(|message| {
                    message.content.push(AssistantContent::ToolCall(ToolCall {
                        id: call.id.clone(),
                        name: call.name.clone(),
                        arguments: json!({}),
                        thought_signature: None,
                        namespace: None,
                        arguments_error: None,
                    }));
                });
                sender.push(AssistantMessageEvent::ToolCallStart {
                    content_index: index,
                    partial: partial.clone(),
                });
                let mut arguments = ToolCallArgumentsStream::default();
                for chunk in split_string_by_token_size(
                    &call.arguments.to_string(),
                    pacing.min_token_size,
                    pacing.max_token_size,
                ) {
                    schedule_chunk(&chunk, pacing.tokens_per_second).await;
                    if pacing.aborted() {
                        finish_aborted(sender, &partial);
                        return Ok(());
                    }
                    if let Some(preview) = arguments.append_changed(&chunk) {
                        partial.update(|message| {
                            if let Some(AssistantContent::ToolCall(current)) =
                                message.content.get_mut(index)
                            {
                                current.arguments = preview;
                            }
                        });
                    }
                    sender.push(AssistantMessageEvent::ToolCallDelta {
                        content_index: index,
                        delta: chunk,
                        partial: partial.clone(),
                    });
                }
                partial.update(|message| {
                    if let Some(AssistantContent::ToolCall(current)) =
                        message.content.get_mut(index)
                    {
                        current.arguments = call.arguments.clone();
                    }
                });
                sender.push(AssistantMessageEvent::ToolCallEnd {
                    content_index: index,
                    tool_call: block.clone(),
                    partial: partial.clone(),
                });
            }
        }
    }
    match message.stop_reason {
        StopReason::Pending => Err((
            sender,
            StreamError::new("Faux response ended without a stop reason"),
        )),
        reason @ (StopReason::Error | StopReason::Aborted) => {
            let shared = SharedAssistantMessage::new(message);
            sender.finish(
                AssistantMessageEvent::Error {
                    reason,
                    error: shared.clone(),
                },
                shared,
            );
            Ok(())
        }
        reason => {
            let shared = SharedAssistantMessage::new(message);
            sender.finish(
                AssistantMessageEvent::Done {
                    reason,
                    message: shared.clone(),
                },
                shared,
            );
            Ok(())
        }
    }
}

struct DeferredEntry {
    handle: DeferredHandle,
    step: FauxResponseStep,
    context: TranscriptContext,
    options: SimpleStreamOptions,
    model: Arc<Model>,
    pending_fetches: usize,
    cancelled: bool,
    final_message: Option<AssistantMessage>,
}

#[derive(Default)]
struct FauxShared {
    pending: Vec<FauxResponseStep>,
    state: FauxProviderState,
    prompt_cache: PromptCache,
    deferred: HashMap<String, DeferredEntry>,
}

struct FauxCore {
    api: String,
    provider: String,
    min_token_size: usize,
    max_token_size: usize,
    tokens_per_second: Option<f64>,
    deferred: FauxDeferredOptions,
    shared: Mutex<FauxShared>,
}

impl FauxCore {
    fn shared(&self) -> MutexGuard<'_, FauxShared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn stream(
        self: &Arc<Self>,
        model: Arc<Model>,
        context: TranscriptContext,
        options: SimpleStreamOptions,
    ) -> AssistantMessageEventStream {
        let (sender, stream) = AssistantMessageEventStream::channel();
        let (step, state) = {
            let mut shared = self.shared();
            let step = if shared.pending.is_empty() {
                None
            } else {
                Some(shared.pending.remove(0))
            };
            shared.state.call_count += 1;
            (step, shared.state.clone())
        };
        let core = self.clone();
        tokio::spawn(async move {
            tokio::task::yield_now().await;
            let outcome = core
                .run(sender, step, state, &model, context, options)
                .await;
            if let Err((sender, error)) = outcome {
                let message =
                    create_error_message(&error.message, &core.api, &core.provider, &model.id);
                let shared = SharedAssistantMessage::new(message);
                sender.finish(
                    AssistantMessageEvent::Error {
                        reason: StopReason::Error,
                        error: shared.clone(),
                    },
                    shared,
                );
            }
        });
        stream
    }

    async fn run(
        &self,
        sender: EventSender,
        step: Option<FauxResponseStep>,
        state: FauxProviderState,
        model: &Arc<Model>,
        context: TranscriptContext,
        options: SimpleStreamOptions,
    ) -> Result<(), (EventSender, StreamError)> {
        if let Some(hooks) = &options.stream.hooks
            && let Err(error) = hooks
                .on_response(
                    &HttpResponseInfo {
                        status: 200,
                        headers: Default::default(),
                    },
                    model,
                )
                .await
        {
            return Err((sender, error));
        }
        let Some(step) = step else {
            let message = {
                let mut shared = self.shared();
                with_usage_estimate(
                    create_error_message(
                        "No more faux responses queued",
                        &self.api,
                        &self.provider,
                        &model.id,
                    ),
                    &context,
                    &options.stream,
                    &mut shared.prompt_cache,
                )
            };
            let shared = SharedAssistantMessage::new(message);
            sender.finish(
                AssistantMessageEvent::Error {
                    reason: StopReason::Error,
                    error: shared.clone(),
                },
                shared,
            );
            return Ok(());
        };
        if options
            .stream
            .deferred
            .as_ref()
            .is_some_and(DeferredRequest::is_requested)
        {
            let handle = DeferredHandle {
                provider: model.provider.clone(),
                model_id: model.id.clone(),
                api: model.api.clone(),
                id: random_id("deferred"),
                expires_at: None,
                poll_after_ms: self.deferred.poll_after_ms,
                data: None,
            };
            self.shared().deferred.insert(
                handle.id.clone(),
                DeferredEntry {
                    handle: handle.clone(),
                    step,
                    context,
                    options: options.clone(),
                    model: model.clone(),
                    pending_fetches: self.deferred.pending_fetches,
                    cancelled: false,
                    final_message: None,
                },
            );
            let pacing = self.pacing(options.stream.signal.clone());
            return stream_with_deltas(sender, create_deferred_message(model, &handle), pacing)
                .await;
        }
        let message = match self
            .resolve_response(step, state, model, &context, &options)
            .await
        {
            Ok(message) => message,
            Err(error) => return Err((sender, error)),
        };
        let pacing = self.pacing(options.stream.signal.clone());
        stream_with_deltas(sender, message, pacing).await
    }

    fn pacing(&self, signal: Option<CancellationToken>) -> Pacing {
        Pacing {
            min_token_size: self.min_token_size,
            max_token_size: self.max_token_size,
            tokens_per_second: self.tokens_per_second,
            signal,
        }
    }

    async fn resolve_response(
        &self,
        step: FauxResponseStep,
        state: FauxProviderState,
        model: &Arc<Model>,
        context: &TranscriptContext,
        options: &SimpleStreamOptions,
    ) -> Result<AssistantMessage, StreamError> {
        let resolved = match step {
            FauxResponseStep::Message(message) => *message,
            FauxResponseStep::Factory(factory) => {
                factory(FauxRequest {
                    context: context.clone(),
                    options: options.clone(),
                    state,
                    model: model.clone(),
                })
                .await?
            }
        };
        let mut shared = self.shared();
        Ok(with_usage_estimate(
            clone_message(resolved, &self.api, &self.provider, &model.id),
            context,
            &options.stream,
            &mut shared.prompt_cache,
        ))
    }

    fn fetch_deferred(
        self: &Arc<Self>,
        model: Arc<Model>,
        handle: DeferredHandle,
        options: DeferredFetchOptions,
    ) -> AssistantMessageEventStream {
        let (sender, stream) = AssistantMessageEventStream::channel();
        self.shared().state.deferred_fetch_count += 1;
        let core = self.clone();
        tokio::spawn(async move {
            tokio::task::yield_now().await;
            let outcome = core.run_fetch(sender, &model, &handle, &options).await;
            if let Err((sender, error)) = outcome {
                let message =
                    create_error_message(&error.message, &core.api, &core.provider, &model.id);
                let shared = SharedAssistantMessage::new(message);
                sender.finish(
                    AssistantMessageEvent::Error {
                        reason: StopReason::Error,
                        error: shared.clone(),
                    },
                    shared,
                );
            }
        });
        stream
    }

    async fn run_fetch(
        &self,
        sender: EventSender,
        model: &Arc<Model>,
        handle: &DeferredHandle,
        options: &DeferredFetchOptions,
    ) -> Result<(), (EventSender, StreamError)> {
        if let Some(hooks) = &options.stream.hooks
            && let Err(error) = hooks
                .on_response(
                    &HttpResponseInfo {
                        status: 200,
                        headers: Default::default(),
                    },
                    model,
                )
                .await
        {
            return Err((sender, error));
        }
        let pacing = self.pacing(options.stream.signal.clone());
        let pending = {
            let mut shared = self.shared();
            let Some(entry) = shared.deferred.get_mut(&handle.id).filter(|entry| {
                entry.handle.provider == handle.provider
                    && entry.handle.model_id == handle.model_id
                    && entry.handle.api == handle.api
            }) else {
                return Err((
                    sender,
                    StreamError::new(format!("Unknown faux deferred response: {}", handle.id)),
                ));
            };
            if entry.cancelled {
                return Err((
                    sender,
                    StreamError::new(format!(
                        "Faux deferred response was cancelled: {}",
                        handle.id
                    )),
                ));
            }
            if entry.pending_fetches > 0 {
                entry.pending_fetches -= 1;
                Some(entry.handle.clone())
            } else {
                None
            }
        };
        if let Some(entry_handle) = pending {
            return stream_with_deltas(
                sender,
                create_deferred_message(model, &entry_handle),
                pacing,
            )
            .await;
        }
        let existing = self
            .shared()
            .deferred
            .get(&handle.id)
            .and_then(|entry| entry.final_message.clone());
        let message = match existing {
            Some(message) => message,
            None => {
                let (step, context, mut submission, entry_model, state) = {
                    let shared = self.shared();
                    let Some(entry) = shared.deferred.get(&handle.id) else {
                        return Err((
                            sender,
                            StreamError::new(format!(
                                "Unknown faux deferred response: {}",
                                handle.id
                            )),
                        ));
                    };
                    (
                        entry.step.clone(),
                        entry.context.clone(),
                        entry.options.clone(),
                        entry.model.clone(),
                        shared.state.clone(),
                    )
                };
                submission.stream.deferred = None;
                submission.stream.signal = None;
                submission.stream.hooks = None;
                let message = match self
                    .resolve_response(step, state, &entry_model, &context, &submission)
                    .await
                {
                    Ok(message) => message,
                    Err(error) => create_error_message(
                        &error.message,
                        &self.api,
                        &self.provider,
                        &entry_model.id,
                    ),
                };
                if let Some(entry) = self.shared().deferred.get_mut(&handle.id) {
                    entry.final_message = Some(message.clone());
                }
                message
            }
        };
        stream_with_deltas(sender, message, pacing).await
    }

    async fn cancel_deferred(
        &self,
        model: Arc<Model>,
        handle: DeferredHandle,
        options: DeferredCancelOptions,
    ) -> Result<(), StreamError> {
        {
            let mut shared = self.shared();
            shared.state.cancelled_deferred.push(handle.clone());
            if let Some(entry) = shared.deferred.get_mut(&handle.id) {
                entry.cancelled = true;
            }
        }
        if let Some(hooks) = &options.hooks {
            hooks
                .on_response(
                    &HttpResponseInfo {
                        status: 200,
                        headers: Default::default(),
                    },
                    &model,
                )
                .await?;
        }
        Ok(())
    }
}

struct FauxStreams(Arc<FauxCore>);

impl ProviderStreams for FauxStreams {
    fn stream(
        &self,
        model: Arc<Model>,
        context: TranscriptContext,
        options: ApiStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        Ok(self.0.stream(
            model,
            context,
            SimpleStreamOptions {
                stream: options.stream,
                ..Default::default()
            },
        ))
    }

    fn stream_simple(
        &self,
        model: Arc<Model>,
        context: TranscriptContext,
        options: SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        Ok(self.0.stream(model, context, options))
    }

    fn fetch_deferred(
        &self,
        model: Arc<Model>,
        handle: DeferredHandle,
        options: DeferredFetchOptions,
    ) -> Option<Result<AssistantMessageEventStream, StreamError>> {
        Some(Ok(self.0.fetch_deferred(model, handle, options)))
    }

    fn cancel_deferred(
        &self,
        model: Arc<Model>,
        handle: DeferredHandle,
        options: DeferredCancelOptions,
    ) -> Option<BoxFuture<'static, Result<(), StreamError>>> {
        let core = self.0.clone();
        Some(Box::pin(async move {
            core.cancel_deferred(model, handle, options).await
        }))
    }
}

struct FauxAuth;

impl ApiKeyAuth for FauxAuth {
    fn name(&self) -> &str {
        "Faux"
    }

    fn resolve<'a>(
        &'a self,
        _ctx: &'a dyn AuthContext,
        _credential: Option<&'a ApiKeyCredential>,
        _signal: &'a CancellationToken,
    ) -> AuthFuture<'a, Option<AuthResult>> {
        Box::pin(async {
            Ok(Some(AuthResult {
                session_env: None,
                auth: ModelAuth::default(),
                env: None,
                source: None,
            }))
        })
    }
}

pub struct FauxProviderHandle {
    pub provider: Arc<dyn Provider>,
    pub api: String,
    pub models: Vec<Arc<Model>>,
    core: Arc<FauxCore>,
}

impl FauxProviderHandle {
    pub fn get_model(&self, model_id: Option<&str>) -> Option<Arc<Model>> {
        match model_id.filter(|id| !id.is_empty()) {
            None => self.models.first().cloned(),
            Some(id) => self.models.iter().find(|model| model.id == id).cloned(),
        }
    }

    pub fn state(&self) -> FauxProviderState {
        self.core.shared().state.clone()
    }

    pub fn set_responses(&self, responses: Vec<FauxResponseStep>) {
        self.core.shared().pending = responses;
    }

    pub fn append_responses(&self, responses: Vec<FauxResponseStep>) {
        self.core.shared().pending.extend(responses);
    }

    pub fn get_pending_response_count(&self) -> usize {
        self.core.shared().pending.len()
    }
}

fn build_models(definitions: &[FauxModelDefinition], api: &str, provider: &str) -> Vec<Arc<Model>> {
    let default_definition = FauxModelDefinition {
        id: DEFAULT_MODEL_ID.into(),
        name: Some(DEFAULT_MODEL_NAME.into()),
        ..Default::default()
    };
    let definitions: Vec<&FauxModelDefinition> = if definitions.is_empty() {
        vec![&default_definition]
    } else {
        definitions.iter().collect()
    };
    definitions
        .into_iter()
        .filter_map(|definition| {
            let cost = definition.cost.clone().unwrap_or_default();
            let mut value = json!({
                "id": definition.id,
                "name": definition.name.clone().unwrap_or_else(|| definition.id.clone()),
                "api": api,
                "provider": provider,
                "baseUrl": DEFAULT_BASE_URL,
                "reasoning": definition.reasoning.unwrap_or(false),
                "input": definition
                    .input
                    .clone()
                    .unwrap_or_else(|| vec![InputModality::Text, InputModality::Image]),
                "cost": cost,
                "contextWindow": definition.context_window.unwrap_or(128_000),
                "maxTokens": definition.max_tokens.unwrap_or(16_384),
            });
            if let (Some(limits), Some(object)) = (&definition.input_limits, value.as_object_mut())
            {
                object.insert("inputLimits".into(), serde_json::to_value(limits).ok()?);
            }
            serde_json::from_value::<Model>(value).ok().map(Arc::new)
        })
        .collect()
}

pub fn faux_provider(options: RegisterFauxProviderOptions) -> FauxProviderHandle {
    let api = options
        .api
        .clone()
        .unwrap_or_else(|| random_id(DEFAULT_API));
    let provider_id = options
        .provider
        .clone()
        .unwrap_or_else(|| DEFAULT_PROVIDER.into());
    let min_token_size = 1.max(
        options
            .token_size_min
            .unwrap_or(DEFAULT_MIN_TOKEN_SIZE)
            .min(options.token_size_max.unwrap_or(DEFAULT_MAX_TOKEN_SIZE)),
    );
    let max_token_size =
        min_token_size.max(options.token_size_max.unwrap_or(DEFAULT_MAX_TOKEN_SIZE));
    let models = build_models(&options.models, &api, &provider_id);
    let core = Arc::new(FauxCore {
        api: api.clone(),
        provider: provider_id.clone(),
        min_token_size,
        max_token_size,
        tokens_per_second: options.tokens_per_second,
        deferred: options.deferred.clone().unwrap_or_default(),
        shared: Mutex::default(),
    });
    let mut provider_options = CreateProviderOptions::new(
        provider_id,
        ProviderAuth {
            api_key: Some(Arc::new(FauxAuth)),
            oauth: None,
        },
    );
    provider_options.models = models.iter().cloned().map(AnyModel::Chat).collect();
    provider_options.api = Some(ProviderApis::Single(Arc::new(FauxStreams(core.clone()))));
    let provider: Arc<dyn Provider> = match create_provider(provider_options) {
        Ok(provider) => provider,
        // INFALLIBLE: 단일 api를 넘기므로 create_provider는 실패하지 않는다.
        Err(error) => panic!("{error}"),
    };
    FauxProviderHandle {
        provider,
        api,
        models,
        core,
    }
}
