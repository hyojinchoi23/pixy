use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use futures::{FutureExt, future::BoxFuture};
use indexmap::IndexMap;
use parking_lot::Mutex;
use pixy_ai::{
    auth::types::{
        AuthError, AuthErrorKind, AuthEvent, AuthFuture, AuthInfoLink, AuthInteraction, AuthPrompt,
        AuthPromptOption, LoginOptions, ModelAuth, OAuthAuth, OAuthCredential,
    },
    models::{ProviderClassifier, ProviderImages},
    types::{
        AnyModel, AssistantContent, AssistantImages, AssistantMessage, AssistantMessageEvent,
        AssistantMessageEventStream, ClassifierContext, ClassifierModel, ClassifierOptions,
        ClassifierResult, ImageModel, ImagesContext, ImagesOptions, InputModality, JsonObject,
        Model, ModelType, OneShotStopReason, SharedAssistantMessage, SimpleStreamOptions,
        StopReason, StreamError, StreamHooks, StreamOptions, ThinkingLevel, TranscriptContext,
        Usage,
    },
    utils::event_stream::EventSender,
};
use pixy_ext_host::BridgeReply;
use pixy_identity as identity;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio_util::sync::CancellationToken;

use crate::core::{
    extensions::{
        ExtensionContext, ExtensionUIContext, MarkdownMessageType, MarkdownTransformContext,
        ModelRoute, ModelRouteReason, ModelRouteRequest, ModelSelection, ProviderConfig,
        RenderComponent, RenderOptions, RenderShell, Subscription, TerminalInputResult,
        ToolCallRenderer, ToolRenderers, ToolResultRenderer, UiRequest, UiResponse, UiUpdate,
        VirtualModelDefinition, WorkingIndicator,
    },
    model_config::ModelsJsonModel,
    model_runtime::direct_stream_options,
    provider_composer::{ModifyModelsHook, ProviderStream, RefreshModelsHook},
    virtual_models::is_virtual_model,
};

use super::{ExtShared, Scope};

type Reply = Result<Value, String>;
type Publisher = (String, Arc<dyn crate::core::models_store::ModelsStore>);

fn ready(reply: Reply) -> BridgeReply {
    BridgeReply::Ready(reply)
}

fn pending(future: impl Future<Output = Reply> + Send + 'static) -> BridgeReply {
    BridgeReply::Pending(future.boxed())
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn required_text(value: &Value, key: &str) -> Result<String, String> {
    text(value, key).ok_or_else(|| format!("Missing string field \"{key}\""))
}

fn handler_id(value: &Value, key: &str) -> Option<u64> {
    value.get(key).and_then(Value::as_u64)
}

fn decode<T: serde::de::DeserializeOwned>(value: Value, what: &str) -> Result<T, String> {
    serde_json::from_value(value).map_err(|error| format!("Invalid {what}: {error}"))
}

fn present(value: &Value, key: &str) -> Option<Value> {
    value.get(key).filter(|value| !value.is_null()).cloned()
}

pub(super) enum AuthRequest {
    Notify(AuthEvent),
    Prompt {
        prompt: AuthPrompt,
        reply: tokio::sync::oneshot::Sender<Result<String, String>>,
    },
}

struct ProviderStreamState {
    sender: EventSender,
    message: SharedAssistantMessage,
    model: Arc<Model>,
    hooks: Option<Arc<dyn StreamHooks>>,
}

enum StashedRenderer {
    Call(ToolCallRenderer),
    Result(ToolResultRenderer),
}

#[derive(Default)]
pub(super) struct RegState {
    streams: Mutex<HashMap<u64, ProviderStreamState>>,
    next_stream: AtomicU64,
    model_streams: Mutex<HashMap<u64, Arc<ModelStreamEntry>>>,
    next_model_stream: AtomicU64,
    auth: Mutex<HashMap<u64, UnboundedSender<AuthRequest>>>,
    next_auth: AtomicU64,
    component_host: Mutex<Option<(u64, u64, u64)>>,
    customs: Mutex<HashMap<u64, tokio::sync::oneshot::Sender<Value>>>,
    renderer_stash: Mutex<HashMap<usize, (u64, StashedRenderer)>>,
    next_stash: AtomicU64,
    publishers: Mutex<HashMap<u64, Publisher>>,
    next_publisher: AtomicU64,
    native_components: Mutex<HashMap<u64, RenderComponent>>,
    next_native: AtomicU64,
    local_renderers: Mutex<HashMap<usize, u64>>,
}

struct ModelStreamEntry {
    scope: u64,
    stream: tokio::sync::Mutex<AssistantMessageEventStream>,
    cancel: CancellationToken,
}

impl RegState {
    pub(super) fn release_model_streams(&self, scope: Option<u64>) {
        let released: Vec<Arc<ModelStreamEntry>> = {
            let mut streams = self.model_streams.lock();
            let ids: Vec<u64> = streams
                .iter()
                .filter(|(_, entry)| scope.is_none_or(|scope| entry.scope == scope))
                .map(|(id, _)| *id)
                .collect();
            ids.iter().filter_map(|id| streams.remove(id)).collect()
        };
        for entry in released {
            entry.cancel.cancel();
        }
    }
}

pub struct JsRenderComponent {
    shared: Arc<ExtShared>,
    id: u64,
}

impl JsRenderComponent {
    pub fn render(&self, width: usize) -> Result<Vec<String>, String> {
        let (render, _, _) = component_host(&self.shared)?;
        let ctx = self.shared.api().context()?;
        let value = self.shared.invoke_blocking(
            render,
            Scope::of(ctx),
            json!({ "id": self.id, "width": width }),
        )?;
        Ok(value
            .as_array()
            .map(|lines| {
                lines
                    .iter()
                    .map(|line| line.as_str().unwrap_or_default().to_owned())
                    .collect()
            })
            .unwrap_or_default())
    }
}

impl JsRenderComponent {
    pub fn handle_input(&self, data: &str) -> Result<(), String> {
        let (_, _, input) = component_host(&self.shared)?;
        let ctx = self.shared.api().context()?;
        self.shared.invoke_blocking(
            input,
            Scope::of(ctx),
            json!({ "id": self.id, "data": data }),
        )?;
        Ok(())
    }
}

impl Drop for JsRenderComponent {
    fn drop(&mut self) {
        if let Ok((_, release, _)) = component_host(&self.shared) {
            self.shared.spawn_invoke(release, json!({ "id": self.id }));
        }
    }
}

fn component_host(shared: &Arc<ExtShared>) -> Result<(u64, u64, u64), String> {
    shared
        .reg
        .component_host
        .lock()
        .ok_or_else(|| "The component host is not registered".to_owned())
}

fn component_of(shared: &Arc<ExtShared>, value: &Value) -> Option<RenderComponent> {
    let id = value
        .get("componentId")
        .or_else(|| value.get("component"))?
        .as_u64()?;
    let component: RenderComponent = Arc::new(JsRenderComponent {
        shared: shared.clone(),
        id,
    });
    Some(component)
}

pub(super) fn dispatch(
    shared: &Arc<ExtShared>,
    name: &str,
    scope: u64,
    arg: &Value,
) -> Option<BridgeReply> {
    Some(match name {
        "systemPrompt.registerReset" => ready(
            arg.as_u64()
                .ok_or_else(|| "Missing system prompt reset handler".to_owned())
                .and_then(|id| {
                    shared
                        .reset_system_prompt_options
                        .set(id)
                        .map_err(|_| "System prompt reset handler is already registered".to_owned())
                })
                .map(|()| Value::Null),
        ),
        "provider.push" => ready(provider_push(shared, arg)),
        "auth.notify" | "auth.prompt" => auth_request(shared, name, arg),
        "ui.custom" => ui_custom(shared, scope, arg),
        "hooks.payload" | "hooks.response" | "hooks.streamEvent" => hook_call(shared, name, arg),
        "models.publish" => models_publish(shared, arg),
        "models.complete" => models_complete(shared, scope, arg),
        "models.stream" => models_stream_start(shared, scope, arg, StreamMode::Raw),
        "models.streamSimple" => models_stream_start(shared, scope, arg, StreamMode::Simple),
        "models.streamNext" => models_stream_next(shared, arg),
        "models.classify" => models_classify(shared, scope, arg),
        "models.getApiKeyAndHeaders" => models_auth(shared, scope, arg, false),
        "models.getApiKeyForProvider" => models_auth(shared, scope, arg, true),
        _ => return None,
    })
}

pub(super) fn extension_call(shared: &Arc<ExtShared>, name: &str, arg: Value) -> Option<Reply> {
    let api = shared.api();
    Some(match name {
        identity::EXTENSION_BRIDGE_REGISTER_PROVIDER => register_provider(shared, arg),
        identity::EXTENSION_BRIDGE_UNREGISTER_PROVIDER => api
            .unregister_provider(arg.as_str().unwrap_or_default())
            .map(|()| Value::Null),
        identity::EXTENSION_BRIDGE_REGISTER_MCP_SERVER => (|| {
            let name = required_text(&arg, "name")?;
            api.register_mcp_server(name, arg.get("config").cloned().unwrap_or(Value::Null))?;
            Ok(Value::Null)
        })(),
        identity::EXTENSION_BRIDGE_UNREGISTER_MCP_SERVER => api
            .unregister_mcp_server(arg.as_str().unwrap_or_default())
            .map(|()| Value::Null),
        identity::EXTENSION_BRIDGE_GET_MCP_SERVERS => api.get_mcp_servers().map(|servers| {
            Value::Array(
                servers
                    .into_iter()
                    .map(|server| {
                        json!({
                            "name": server.name,
                            "config": server.config,
                            "extensionPath": server.extension_path.to_string_lossy(),
                        })
                    })
                    .collect(),
            )
        }),
        identity::EXTENSION_BRIDGE_REGISTER_VIRTUAL_MODEL => register_virtual_model(shared, &arg),
        identity::EXTENSION_BRIDGE_UNREGISTER_VIRTUAL_MODEL => (|| {
            api.unregister_virtual_model(
                required_text(&arg, "provider")?,
                required_text(&arg, "id")?,
            )?;
            Ok(Value::Null)
        })(),
        identity::EXTENSION_BRIDGE_REGISTER_COMPONENT_HOST => {
            let render = handler_id(&arg, "render");
            let release = handler_id(&arg, "release");
            let input = handler_id(&arg, "input");
            *shared.reg.component_host.lock() = render
                .zip(release)
                .zip(input)
                .map(|((render, release), input)| (render, release, input));
            Ok(Value::Null)
        }
        identity::EXTENSION_BRIDGE_REGISTER_MESSAGE_RENDERER => {
            register_message_renderer(shared, &arg)
        }
        identity::EXTENSION_BRIDGE_REGISTER_ENTRY_RENDERER => register_entry_renderer(shared, &arg),
        identity::EXTENSION_BRIDGE_REGISTER_MARKDOWN_TRANSFORMER => {
            register_markdown_transformer(shared, &arg)
        }
        identity::EXTENSION_BRIDGE_REGISTER_TOOL_RENDERER => register_tool_renderer(shared, &arg),
        _ => return None,
    })
}

fn timestamp_now() -> i64 {
    pixy_ai::utils::event_stream::now_ms()
}

fn blank_message(model: &Model) -> AssistantMessage {
    AssistantMessage {
        content: Vec::new(),
        api: model.api.clone(),
        provider: model.provider.clone(),
        model: model.id.clone(),
        usage: Usage::default(),
        stop_reason: StopReason::Stop,
        timestamp: timestamp_now(),
        response_model: None,
        response_id: None,
        raw_stop_reason: None,
        error_message: None,
        error_info: None,
        duration_ms: None,
        metadata: Map::new(),
    }
}

fn register_provider(shared: &Arc<ExtShared>, arg: Value) -> Reply {
    let name = required_text(&arg, "name")?;
    let mut config = ProviderConfig {
        name: text(&arg, "displayName"),
        base_url: text(&arg, "baseUrl"),
        api_key: text(&arg, "apiKey"),
        api: text(&arg, "api"),
        auth_header: arg.get("authHeader").and_then(Value::as_bool),
        ..ProviderConfig::default()
    };
    if let Some(headers) = present(&arg, "headers") {
        config.headers = Some(decode(headers, "provider headers")?);
    }
    if let Some(models) = present(&arg, "models") {
        config.models = Some(decode::<Vec<ModelsJsonModel>>(models, "provider models")?);
    }
    if let Some(oauth) = present(&arg, "oauth") {
        let oauth: Arc<dyn OAuthAuth> = Arc::new(JsOAuth {
            shared: shared.clone(),
            name: required_text(&oauth, "name")?,
            subscription: oauth
                .get("isSubscription")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            login: handler_id(&oauth, "login").ok_or("Missing oauth login handler")?,
            refresh: handler_id(&oauth, "refreshToken").ok_or("Missing oauth refresh handler")?,
            api_key: handler_id(&oauth, "getApiKey").ok_or("Missing oauth getApiKey handler")?,
        });
        config.oauth = Some(oauth);
    }
    if let Some(other) = present(&arg, "otherModels") {
        let items: Vec<Value> = decode(other, "provider models")?;
        let mut models = Vec::new();
        for item in items {
            models.push(
                AnyModel::from_value(item.clone())
                    .ok_or_else(|| format!("Invalid provider model: {item}"))?,
            );
        }
        config.other_models = Some(models);
    }
    if let Some(handler) = handler_id(&arg, "classifier") {
        config.classifier = Some(Arc::new(JsClassifier {
            shared: shared.clone(),
            handler,
        }));
    }
    if let Some(handler) = handler_id(&arg, "images") {
        config.images = Some(Arc::new(JsImages {
            shared: shared.clone(),
            handler,
        }));
    }
    if let Some(handler) = handler_id(&arg, "refreshModels") {
        let owner = shared.clone();
        let hook: RefreshModelsHook = Arc::new(move |request| {
            let owner = owner.clone();
            async move {
                let ctx = owner.api().context()?;
                let token = owner.reg.next_publisher.fetch_add(1, Ordering::Relaxed) + 1;
                if let Some(store) = request.store.clone() {
                    owner
                        .reg
                        .publishers
                        .lock()
                        .insert(token, (request.provider.clone(), store));
                }
                let payload = json!({
                    "credential": serde_json::to_value(&request.credential).unwrap_or(Value::Null),
                    "allowNetwork": request.allow_network,
                    "baseUrl": request.base_url,
                    "publisher": token,
                });
                let scope = Scope {
                    signal: request.signal.clone(),
                    ..Scope::of(ctx)
                };
                let value = owner.invoke(handler, scope, payload).await;
                owner.reg.publishers.lock().remove(&token);
                decode::<Vec<ModelsJsonModel>>(value?, "refreshed provider models")
            }
            .boxed()
        });
        config.refresh_models = Some(hook);
    }
    if let Some(handler) =
        present(&arg, "oauth").and_then(|oauth| handler_id(&oauth, "modifyModels"))
    {
        let owner = shared.clone();
        let hook: ModifyModelsHook = Arc::new(move |models, credential| {
            let ctx = owner.api().context()?;
            let value = owner.invoke_blocking(
                handler,
                Scope::of(ctx),
                json!({ "models": models, "credentials": credential_json(credential) }),
            )?;
            decode::<Vec<Value>>(value, "modified provider models")
        });
        config.modify_models = Some(hook);
    }
    if let Some(handler) = handler_id(&arg, "streamSimple") {
        let owner = shared.clone();
        let stream: Arc<ProviderStream> = Arc::new(move |model, context, options| {
            start_provider_stream(&owner, handler, &model, &context, options)
        });
        config.stream_simple = Some(stream);
    }
    shared.api().register_provider(name, config)?;
    Ok(Value::Null)
}

fn stream_options_json(stream: &StreamOptions) -> Map<String, Value> {
    let headers: Map<String, Value> = stream
        .headers
        .iter()
        .map(|(key, value)| {
            (
                key.clone(),
                value.clone().map_or(Value::Null, Value::String),
            )
        })
        .collect();
    let mut value = Map::new();
    value.insert("apiKey".into(), json!(stream.api_key));
    value.insert("headers".into(), Value::Object(headers));
    value.insert("sessionId".into(), json!(stream.session_id));
    value.insert("maxTokens".into(), json!(stream.max_tokens));
    value.insert("temperature".into(), json!(stream.temperature));
    value.insert("timeoutMs".into(), json!(stream.timeout_ms));
    value.insert("maxRetries".into(), json!(stream.max_retries));
    value.insert("metadata".into(), Value::Object(stream.metadata.clone()));
    value
}

fn options_json(options: &SimpleStreamOptions) -> Value {
    let mut value = stream_options_json(&options.stream);
    value.insert(
        "reasoning".into(),
        serde_json::to_value(options.reasoning).unwrap_or(Value::Null),
    );
    value.insert(
        "toolChoice".into(),
        options.tool_choice.clone().unwrap_or(Value::Null),
    );
    value.insert(
        "thinkingBudgets".into(),
        serde_json::to_value(&options.thinking_budgets).unwrap_or(Value::Null),
    );
    value.retain(|_, value| !value.is_null());
    Value::Object(value)
}

fn start_provider_stream(
    shared: &Arc<ExtShared>,
    handler: u64,
    model: &Arc<Model>,
    context: &TranscriptContext,
    options: SimpleStreamOptions,
) -> Result<AssistantMessageEventStream, StreamError> {
    let (sender, stream) = AssistantMessageEventStream::channel();
    let id = shared.reg.next_stream.fetch_add(1, Ordering::Relaxed) + 1;
    shared.reg.streams.lock().insert(
        id,
        ProviderStreamState {
            sender,
            message: SharedAssistantMessage::new(blank_message(model)),
            model: model.clone(),
            hooks: options.stream.hooks.clone(),
        },
    );
    let payload = json!({
        "streamId": id,
        "model": serde_json::to_value(&**model).map_err(|error| StreamError::new(error.to_string()))?,
        "context": serde_json::to_value(context).map_err(|error| StreamError::new(error.to_string()))?,
        "options": options_json(&options),
        "hasSignal": options.stream.signal.is_some(),
        "hasHooks": options.stream.hooks.is_some(),
    });
    let owner = shared.clone();
    let signal = options.stream.signal.clone();
    let failed_model = model.clone();
    (shared.spawn)(Box::pin(async move {
        let outcome = match owner.api().context() {
            Ok(ctx) => {
                let scope = Scope {
                    signal,
                    ..Scope::of(ctx)
                };
                owner.invoke(handler, scope, payload).await.map(|_| ())
            }
            Err(error) => Err(error),
        };
        let message = match outcome {
            Ok(()) => "The provider stream ended without a result".to_owned(),
            Err(error) => error,
        };
        fail_stream(&owner, id, &failed_model, &message);
    }));
    Ok(stream)
}

fn fail_stream(shared: &Arc<ExtShared>, id: u64, model: &Model, message: &str) {
    let Some(state) = shared.reg.streams.lock().remove(&id) else {
        return;
    };
    let mut error = blank_message(model);
    error.stop_reason = StopReason::Error;
    error.error_message = Some(message.to_owned());
    state.message.update(|current| *current = error);
    let event = AssistantMessageEvent::Error {
        reason: StopReason::Error,
        error: state.message.clone(),
    };
    state.sender.finish(event, state.message);
}

fn message_of(event: &Value, key: &str) -> Result<AssistantMessage, String> {
    let message = event
        .get(key)
        .cloned()
        .ok_or_else(|| format!("Provider event is missing \"{key}\""))?;
    decode(message, "provider message")
}

fn content_index(event: &Value) -> usize {
    event
        .get("contentIndex")
        .and_then(Value::as_u64)
        .map_or(0, |index| index as usize)
}

fn delta_of(event: &Value) -> String {
    text(event, "delta").unwrap_or_default()
}

fn content_of(event: &Value) -> String {
    text(event, "content").unwrap_or_default()
}

fn stop_reason_of(event: &Value) -> Result<StopReason, String> {
    decode(
        event.get("reason").cloned().unwrap_or(Value::Null),
        "stop reason",
    )
}

fn provider_push(shared: &Arc<ExtShared>, arg: &Value) -> Reply {
    let id = handler_id(arg, "streamId").ok_or("Missing stream id")?;
    let event = arg.get("event").ok_or("Missing event")?;
    let kind = required_text(event, "type")?;
    let mut streams = shared.reg.streams.lock();
    let Some(state) = streams.get_mut(&id) else {
        return Ok(Value::Null);
    };
    let message_key = match kind.as_str() {
        "done" => "message",
        "error" => "error",
        _ => "partial",
    };
    let message = message_of(event, message_key)?;
    state.message.update(|current| *current = message);
    let partial = state.message.clone();
    let index = content_index(event);
    let converted = match kind.as_str() {
        "start" => AssistantMessageEvent::Start { partial },
        "text_start" => AssistantMessageEvent::TextStart {
            content_index: index,
            partial,
        },
        "text_delta" => AssistantMessageEvent::TextDelta {
            content_index: index,
            delta: delta_of(event),
            partial,
        },
        "text_end" => AssistantMessageEvent::TextEnd {
            content_index: index,
            content: content_of(event),
            partial,
        },
        "thinking_start" => AssistantMessageEvent::ThinkingStart {
            content_index: index,
            partial,
        },
        "thinking_delta" => AssistantMessageEvent::ThinkingDelta {
            content_index: index,
            delta: delta_of(event),
            partial,
        },
        "thinking_end" => AssistantMessageEvent::ThinkingEnd {
            content_index: index,
            content: content_of(event),
            partial,
        },
        "toolcall_start" => AssistantMessageEvent::ToolCallStart {
            content_index: index,
            partial,
        },
        "toolcall_delta" => AssistantMessageEvent::ToolCallDelta {
            content_index: index,
            delta: delta_of(event),
            partial,
        },
        "toolcall_end" => AssistantMessageEvent::ToolCallEnd {
            content_index: index,
            tool_call: decode::<AssistantContent>(
                event.get("toolCall").cloned().unwrap_or(Value::Null),
                "tool call",
            )?,
            partial,
        },
        "done" => {
            let event = AssistantMessageEvent::Done {
                reason: stop_reason_of(event)?,
                message: partial.clone(),
            };
            if let Some(state) = streams.remove(&id) {
                state.sender.finish(event, partial);
            }
            return Ok(Value::Null);
        }
        "error" => {
            let event = AssistantMessageEvent::Error {
                reason: stop_reason_of(event)?,
                error: partial.clone(),
            };
            if let Some(state) = streams.remove(&id) {
                state.sender.finish(event, partial);
            }
            return Ok(Value::Null);
        }
        other => return Err(format!("Unknown provider event type \"{other}\"")),
    };
    state.sender.push(converted);
    Ok(Value::Null)
}

struct JsOAuth {
    shared: Arc<ExtShared>,
    name: String,
    subscription: bool,
    login: u64,
    refresh: u64,
    api_key: u64,
}

fn oauth_error(message: impl Into<String>) -> AuthError {
    AuthError::new(AuthErrorKind::OAuth, message)
}

fn credential_json(credential: &OAuthCredential) -> Value {
    serde_json::to_value(credential).unwrap_or(Value::Null)
}

fn credential_from(value: Value) -> Result<OAuthCredential, AuthError> {
    let mut value = value;
    if let Some(object) = value.as_object_mut() {
        object.remove("type");
    }
    serde_json::from_value(value)
        .map_err(|error| oauth_error(format!("Invalid OAuth credentials: {error}")))
}

impl OAuthAuth for JsOAuth {
    fn name(&self) -> &str {
        &self.name
    }

    fn is_subscription(&self) -> bool {
        self.subscription
    }

    fn login<'a>(
        &'a self,
        interaction: &'a dyn AuthInteraction,
        _options: LoginOptions<'a>,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async move {
            let ctx = self.shared.api().context().map_err(oauth_error)?;
            let (requests, mut inbox) = unbounded_channel::<AuthRequest>();
            let auth_id = self.shared.reg.next_auth.fetch_add(1, Ordering::Relaxed) + 1;
            self.shared.reg.auth.lock().insert(auth_id, requests);
            let scope = Scope {
                signal: Some(signal.clone()),
                ..Scope::of(ctx)
            };
            let invoke = self
                .shared
                .invoke(self.login, scope, json!({ "authId": auth_id }));
            let result = serve_auth(invoke, &mut inbox, interaction, signal).await;
            self.shared.reg.auth.lock().remove(&auth_id);
            credential_from(result?)
        })
    }

    fn refresh<'a>(
        &'a self,
        credential: &'a OAuthCredential,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async move {
            let ctx = self.shared.api().context().map_err(oauth_error)?;
            let scope = Scope {
                signal: Some(signal.clone()),
                ..Scope::of(ctx)
            };
            let value = self
                .shared
                .invoke(
                    self.refresh,
                    scope,
                    json!({ "credentials": credential_json(credential) }),
                )
                .await
                .map_err(oauth_error)?;
            credential_from(value)
        })
    }

    fn to_auth<'a>(&'a self, credential: &'a OAuthCredential) -> AuthFuture<'a, ModelAuth> {
        Box::pin(async move {
            let ctx = self.shared.api().context().map_err(oauth_error)?;
            let value = self
                .shared
                .invoke(
                    self.api_key,
                    Scope::of(ctx),
                    json!({ "credentials": credential_json(credential) }),
                )
                .await
                .map_err(oauth_error)?;
            Ok(ModelAuth {
                api_key: value.as_str().map(str::to_owned),
                headers: Default::default(),
                base_url: None,
            })
        })
    }
}

async fn serve_auth(
    invoke: impl Future<Output = Result<Value, String>>,
    inbox: &mut UnboundedReceiver<AuthRequest>,
    interaction: &dyn AuthInteraction,
    signal: &CancellationToken,
) -> Result<Value, AuthError> {
    tokio::pin!(invoke);
    loop {
        tokio::select! {
            result = &mut invoke => {
                while let Ok(request) = inbox.try_recv() {
                    if let AuthRequest::Notify(event) = request {
                        interaction.notify(event);
                    }
                }
                return result.map_err(oauth_error);
            }
            request = inbox.recv() => match request {
                Some(AuthRequest::Notify(event)) => interaction.notify(event),
                Some(AuthRequest::Prompt { prompt, reply }) => {
                    let answer = interaction
                        .prompt(prompt, signal.clone())
                        .await
                        .map_err(|error| error.message);
                    let _ = reply.send(answer);
                }
                None => {}
            },
        }
    }
}

fn auth_request(shared: &Arc<ExtShared>, name: &str, arg: &Value) -> BridgeReply {
    let Some(id) = handler_id(arg, "authId") else {
        return ready(Err("Missing auth id".to_owned()));
    };
    let Some(requests) = shared.reg.auth.lock().get(&id).cloned() else {
        return ready(Err("The login flow is not active".to_owned()));
    };
    if name == "auth.notify" {
        let event = match arg.get("kind").and_then(Value::as_str) {
            Some("auth_url") => AuthEvent::AuthUrl {
                url: text(arg, "url").unwrap_or_default(),
                instructions: text(arg, "instructions"),
            },
            Some("device_code") => AuthEvent::DeviceCode {
                user_code: text(arg, "userCode").unwrap_or_default(),
                verification_uri: text(arg, "verificationUri").unwrap_or_default(),
                open_browser_on_confirm: arg.get("openBrowserOnConfirm").and_then(Value::as_bool),
                copy_code_on_confirm: arg.get("copyCodeOnConfirm").and_then(Value::as_bool),
                interval_seconds: arg.get("intervalSeconds").and_then(Value::as_f64),
                expires_in_seconds: arg.get("expiresInSeconds").and_then(Value::as_u64),
            },
            Some("info") => AuthEvent::Info {
                message: text(arg, "message").unwrap_or_default(),
                links: Vec::<AuthInfoLink>::new(),
            },
            _ => AuthEvent::Progress {
                message: text(arg, "message").unwrap_or_default(),
            },
        };
        let _ = requests.send(AuthRequest::Notify(event));
        return ready(Ok(Value::Null));
    }
    let message = text(arg, "message").unwrap_or_default();
    let prompt = match arg.get("kind").and_then(Value::as_str) {
        Some("manual_code") => AuthPrompt::ManualCode {
            message,
            placeholder: String::new(),
        },
        Some("select") => AuthPrompt::Select {
            message,
            options: arg
                .get("options")
                .and_then(Value::as_array)
                .map(|options| {
                    options
                        .iter()
                        .map(|option| AuthPromptOption {
                            id: text(option, "id").unwrap_or_default(),
                            label: text(option, "label").unwrap_or_default(),
                            description: text(option, "description"),
                        })
                        .collect()
                })
                .unwrap_or_default(),
        },
        _ => AuthPrompt::Text {
            message,
            placeholder: text(arg, "placeholder"),
        },
    };
    let (reply, answer) = tokio::sync::oneshot::channel();
    if requests
        .send(AuthRequest::Prompt { prompt, reply })
        .is_err()
    {
        return ready(Err("The login flow is not active".to_owned()));
    }
    pending(async move {
        match answer.await {
            Ok(Ok(value)) => Ok(Value::String(value)),
            Ok(Err(message)) => Err(message),
            Err(_) => Err("The login flow ended".to_owned()),
        }
    })
}

fn thinking_levels_of(value: &Value) -> Option<Vec<ThinkingLevel>> {
    value.as_array().map(|levels| {
        levels
            .iter()
            .filter_map(|level| serde_json::from_value(level.clone()).ok())
            .collect()
    })
}

fn selection_json(selection: &ModelSelection) -> Value {
    json!({
        "model": serde_json::to_value(&*selection.model).unwrap_or(Value::Null),
        "thinkingLevel": selection.thinking_level.and_then(|level| serde_json::to_value(level).ok()),
    })
}

fn route_request_json(request: &ModelRouteRequest) -> Value {
    json!({
        "model": serde_json::to_value(&*request.model).unwrap_or(Value::Null),
        "thinkingLevel": request.thinking_level,
        "reason": match request.reason {
            ModelRouteReason::User => "user",
            ModelRouteReason::Continuation => "continuation",
            ModelRouteReason::Retry => "retry",
            ModelRouteReason::Direct => "direct",
        },
        "previous": request.previous.as_ref().map(selection_json),
        "failed": request.failed.as_ref().map(|(selection, message)| {
            let mut value = selection_json(selection);
            value["message"] = serde_json::to_value(&**message).unwrap_or(Value::Null);
            value
        }),
        "state": request.state,
        "messages": request.messages.iter().map(|message| (**message).clone()).collect::<Vec<_>>(),
    })
}

fn register_virtual_model(shared: &Arc<ExtShared>, arg: &Value) -> Reply {
    let route_id = handler_id(arg, "route").ok_or("Missing route handler")?;
    let owner = shared.clone();
    let definition = VirtualModelDefinition {
        provider: required_text(arg, "provider")?,
        id: required_text(arg, "id")?,
        name: required_text(arg, "name")?,
        input: arg.get("input").and_then(Value::as_array).map(|items| {
            items
                .iter()
                .filter_map(|item| match item.as_str() {
                    Some("text") => Some(InputModality::Text),
                    Some("image") => Some(InputModality::Image),
                    _ => None,
                })
                .collect()
        }),
        thinking_levels: arg.get("thinkingLevels").and_then(thinking_levels_of),
        context_window: arg.get("contextWindow").and_then(Value::as_i64),
        max_tokens: arg.get("maxTokens").and_then(Value::as_i64),
        route: Arc::new(move |(request, ctx)| {
            let owner = owner.clone();
            async move {
                let mut payload = route_request_json(&request);
                payload["hasSignal"] = Value::Bool(request.signal.is_some());
                let scope = Scope {
                    signal: request.signal.clone(),
                    ..Scope::of(ctx)
                };
                let value = owner.invoke(route_id, scope, payload).await?;
                let model: Model = decode(
                    value.get("model").cloned().unwrap_or(Value::Null),
                    "routed model",
                )?;
                let thinking_level = match value.get("thinkingLevel") {
                    None | Some(Value::Null) => None,
                    Some(level) => Some(decode::<ThinkingLevel>(level.clone(), "thinking level")?),
                };
                Ok(ModelRoute {
                    selection: ModelSelection {
                        model: Arc::new(model),
                        thinking_level,
                    },
                    state: present(&value, "state"),
                })
            }
            .boxed()
        }),
    };
    shared.api().register_virtual_model(definition)?;
    Ok(Value::Null)
}

fn render_invoke(shared: &Arc<ExtShared>, handler: u64, payload: Value) -> Option<Value> {
    let ctx = shared.api().context().ok()?;
    shared
        .invoke_blocking(handler, Scope::of(ctx), payload)
        .ok()
}

fn render_options_json(options: &RenderOptions) -> Value {
    json!({
        "expanded": options.expanded,
        "outputPad": options.output_pad,
    })
}

fn register_message_renderer(shared: &Arc<ExtShared>, arg: &Value) -> Reply {
    let custom_type = required_text(arg, "customType")?;
    let handler = handler_id(arg, "handler").ok_or("Missing renderer handler")?;
    let owner = shared.clone();
    shared.api().register_message_renderer(
        custom_type,
        Arc::new(move |message, options| {
            let reply = render_invoke(
                &owner,
                handler,
                json!({ "message": (**message).clone(), "options": render_options_json(options) }),
            )?;
            component_of(&owner, &reply)
        }),
    )?;
    Ok(Value::Null)
}

fn register_entry_renderer(shared: &Arc<ExtShared>, arg: &Value) -> Reply {
    let custom_type = required_text(arg, "customType")?;
    let handler = handler_id(arg, "handler").ok_or("Missing renderer handler")?;
    let owner = shared.clone();
    shared.api().register_entry_renderer(
        custom_type,
        Arc::new(move |entry, options| {
            let reply = render_invoke(
                &owner,
                handler,
                json!({
                    "entry": serde_json::to_value(entry).unwrap_or(Value::Null),
                    "options": render_options_json(options),
                }),
            )?;
            component_of(&owner, &reply)
        }),
    )?;
    Ok(Value::Null)
}

fn message_type_of(name: &str) -> Option<MarkdownMessageType> {
    Some(match name {
        "user" => MarkdownMessageType::User,
        "assistant" => MarkdownMessageType::Assistant,
        "assistant-thinking" => MarkdownMessageType::AssistantThinking,
        "custom" => MarkdownMessageType::Custom,
        "summary" => MarkdownMessageType::Summary,
        "changelog" => MarkdownMessageType::Changelog,
        _ => return None,
    })
}

fn message_type_name(kind: MarkdownMessageType) -> &'static str {
    match kind {
        MarkdownMessageType::User => "user",
        MarkdownMessageType::Assistant => "assistant",
        MarkdownMessageType::AssistantThinking => "assistant-thinking",
        MarkdownMessageType::Custom => "custom",
        MarkdownMessageType::Summary => "summary",
        MarkdownMessageType::Changelog => "changelog",
    }
}

fn register_markdown_transformer(shared: &Arc<ExtShared>, arg: &Value) -> Reply {
    let handler = handler_id(arg, "handler").ok_or("Missing transformer handler")?;
    let owner = shared.clone();
    let types: Option<Vec<MarkdownMessageType>> = arg
        .get("messageTypes")
        .and_then(Value::as_array)
        .map(|names| {
            names
                .iter()
                .filter_map(|name| name.as_str().and_then(message_type_of))
                .collect()
        });
    shared.api().register_markdown_transformer(
        Arc::new(move |markdown: &str, context: &MarkdownTransformContext| {
            let payload = json!({
                "markdown": markdown,
                "context": {
                    "messageType": message_type_name(context.message_type),
                    "isStreaming": context.is_streaming,
                    "availableWidth": context.available_width,
                    "messageId": context.message_id,
                    "timestamp": context.timestamp,
                },
            });
            render_invoke(&owner, handler, payload)
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_else(|| markdown.to_owned())
        }),
        types.as_deref(),
    )?;
    Ok(Value::Null)
}

fn tool_context_json(context: &crate::core::extensions::ToolRenderContext) -> Value {
    json!({
        "args": context.args,
        "toolCallId": context.tool_call_id,
        "cwd": context.cwd.to_string_lossy(),
        "executionStarted": context.execution_started,
        "argsComplete": context.args_complete,
        "isPartial": context.is_partial,
        "showImages": context.show_images,
        "isError": context.is_error,
        "durationMs": context.duration_ms,
        "expanded": context.options.expanded,
        "outputPad": context.options.output_pad,
    })
}

pub(super) fn tool_renderers(shared: &Arc<ExtShared>, reply: &Value) -> ToolRenderers {
    let call_id = handler_id(reply, "renderCall");
    let result_id = handler_id(reply, "renderResult");
    let mut renderers = ToolRenderers {
        render_shell: match reply.get("renderShell").and_then(Value::as_str) {
            Some("self") => Some(RenderShell::SelfFraming),
            Some("default") => Some(RenderShell::Default),
            _ => None,
        },
        ..ToolRenderers::default()
    };
    if let Some(id) = call_id {
        let owner = shared.clone();
        let registry = shared.clone();
        let render: ToolCallRenderer = Arc::new(move |args, context| {
            let mut payload = tool_context_json(context);
            payload["callArgs"] = args.clone();
            let reply = render_invoke(&owner, id, payload).unwrap_or(Value::Null);
            component_of(&owner, &reply).unwrap_or_else(|| Arc::new(()))
        });
        registry
            .reg
            .local_renderers
            .lock()
            .insert(Arc::as_ptr(&render) as *const () as usize, id);
        renderers.render_call = Some(render);
    }
    if let Some(id) = result_id {
        let owner = shared.clone();
        let registry = shared.clone();
        let render: ToolResultRenderer = Arc::new(move |result, context| {
            let mut payload = tool_context_json(context);
            payload["result"] = serde_json::to_value(result).unwrap_or(Value::Null);
            let reply = render_invoke(&owner, id, payload).unwrap_or(Value::Null);
            component_of(&owner, &reply).unwrap_or_else(|| Arc::new(()))
        });
        registry
            .reg
            .local_renderers
            .lock()
            .insert(Arc::as_ptr(&render) as *const () as usize, id);
        renderers.render_result = Some(render);
    }
    renderers
}

fn describe_previous(shared: &Arc<ExtShared>, previous: &ToolRenderers) -> Value {
    let mut stash = shared.reg.renderer_stash.lock();
    let local = shared.reg.local_renderers.lock();
    let mut describe = |pointer: usize, entry: StashedRenderer| -> Value {
        if let Some(handler) = local.get(&pointer) {
            return json!({ "local": handler });
        }
        let id = match stash.get(&pointer) {
            Some((id, _)) => *id,
            None => {
                let id = shared.reg.next_stash.fetch_add(1, Ordering::Relaxed) + 1;
                stash.insert(pointer, (id, entry));
                id
            }
        };
        json!({ "stash": id })
    };
    let call = previous.render_call.as_ref().map(|render| {
        describe(
            Arc::as_ptr(render) as *const () as usize,
            StashedRenderer::Call(render.clone()),
        )
    });
    let result = previous.render_result.as_ref().map(|render| {
        describe(
            Arc::as_ptr(render) as *const () as usize,
            StashedRenderer::Result(render.clone()),
        )
    });
    json!({
        "renderShell": previous.render_shell.map(|shell| match shell {
            RenderShell::Default => "default",
            RenderShell::SelfFraming => "self",
        }),
        "renderCall": call,
        "renderResult": result,
    })
}

fn tool_context_from(context: &Value) -> crate::core::extensions::ToolRenderContext {
    crate::core::extensions::ToolRenderContext {
        options: RenderOptions {
            expanded: context
                .get("expanded")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            output_pad: context
                .get("outputPad")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize,
            ..RenderOptions::default()
        },
        args: present(context, "args"),
        tool_call_id: text(context, "toolCallId").unwrap_or_default(),
        cwd: text(context, "cwd").map(Into::into).unwrap_or_default(),
        execution_started: context
            .get("executionStarted")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        args_complete: context
            .get("argsComplete")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        is_partial: context
            .get("isPartial")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        show_images: context
            .get("showImages")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        is_error: context
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        ..Default::default()
    }
}

fn toolrenderer_call(shared: &Arc<ExtShared>, method: &str, arg: &Value) -> Reply {
    match method {
        "call" => {
            let id = handler_id(arg, "stash").ok_or("Missing renderer")?;
            let context = tool_context_from(arg.get("context").unwrap_or(&Value::Null));
            let component = {
                let stash = shared.reg.renderer_stash.lock();
                let (_, entry) = stash
                    .values()
                    .find(|(stashed, _)| *stashed == id)
                    .ok_or("Unknown renderer")?;
                match entry {
                    StashedRenderer::Call(render) => {
                        render(arg.get("args").unwrap_or(&Value::Null), &context)
                    }
                    StashedRenderer::Result(render) => {
                        let result: pixy_agent::types::AgentToolResult = decode(
                            arg.get("result").cloned().unwrap_or(Value::Null),
                            "tool result",
                        )?;
                        render(&result, &context)
                    }
                }
            };
            let native = shared.reg.next_native.fetch_add(1, Ordering::Relaxed) + 1;
            shared
                .reg
                .native_components
                .lock()
                .insert(native, component);
            Ok(json!({ "nativeId": native }))
        }
        "render" => {
            let id = handler_id(arg, "nativeId").ok_or("Missing component")?;
            let width = arg.get("width").and_then(Value::as_u64).unwrap_or(80) as usize;
            let component = shared
                .reg
                .native_components
                .lock()
                .get(&id)
                .cloned()
                .ok_or("Unknown component")?;
            let Some(js) = component.downcast_ref::<JsRenderComponent>() else {
                return Ok(json!([]));
            };
            if Arc::ptr_eq(&js.shared, shared) {
                return Err("A component of the same extension cannot be rendered here".to_owned());
            }
            js.render(width).map(|lines| json!(lines))
        }
        other => Err(format!("Unknown host call \"toolrenderer.{other}\"")),
    }
}

fn register_tool_renderer(shared: &Arc<ExtShared>, arg: &Value) -> Reply {
    let handler = handler_id(arg, "handler").ok_or("Missing renderer handler")?;
    let owner = shared.clone();
    let resolved: Arc<Mutex<HashMap<String, Option<ToolRenderers>>>> = Arc::default();
    shared.api().register_tool_renderer(Arc::new(
        move |tool_name: &str, next: &dyn Fn() -> Option<ToolRenderers>| {
            if let Some(cached) = resolved.lock().get(tool_name) {
                return cached.clone();
            }
            let previous = next().map(|previous| describe_previous(&owner, &previous));
            let reply = render_invoke(
                &owner,
                handler,
                json!({ "toolName": tool_name, "previous": previous }),
            )?;
            let renderers = (!reply.is_null()).then(|| tool_renderers(&owner, &reply));
            resolved
                .lock()
                .insert(tool_name.to_owned(), renderers.clone());
            renderers
        },
    ))?;
    Ok(Value::Null)
}

fn string_array(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| item.as_str().unwrap_or_default().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn call(shared: &Arc<ExtShared>, name: &str, scope: u64, arg: Value) -> Option<Reply> {
    let rest = name.split_once('.')?;
    Some(match rest {
        ("models", method) => models_call(shared, method, scope, &arg),
        ("toolrenderer", method) => toolrenderer_call(shared, method, &arg),
        _ => return None,
    })
}

fn models_call(shared: &Arc<ExtShared>, method: &str, scope: u64, arg: &Value) -> Reply {
    let ctx = shared.context(scope)?;
    let encode = |model: Option<Arc<crate::core::model_config::ConfiguredModel>>| {
        model.map_or(Value::Null, |model| {
            serde_json::to_value(&*model).unwrap_or(Value::Null)
        })
    };
    ctx.with_model_registry(|registry| match method {
        "find" => Ok(encode(registry.find(
            &text(arg, "provider").unwrap_or_default(),
            &text(arg, "id").unwrap_or_default(),
        ))),
        "getAll" => Ok(Value::Array(
            registry
                .get_all()
                .into_iter()
                .map(|m| encode(Some(m)))
                .collect(),
        )),
        "getAvailable" => Ok(Value::Array(
            registry
                .get_available()
                .into_iter()
                .map(|m| encode(Some(m)))
                .collect(),
        )),
        "findOfType" | "getModelOfType" => {
            let kind = model_type_arg(arg)?;
            Ok(registry
                .get_model_of_type(
                    kind,
                    &text(arg, "provider").unwrap_or_default(),
                    &text(arg, "id").unwrap_or_default(),
                )
                .map_or(Value::Null, |model| {
                    serde_json::to_value(&model).unwrap_or(Value::Null)
                }))
        }
        "getModelsOfType" | "getAvailableOfType" => {
            let kind = model_type_arg(arg)?;
            let provider = text(arg, "provider");
            let models = if method == "getModelsOfType" {
                registry.get_models_of_type(kind, provider.as_deref())
            } else {
                registry.get_available_of_type(kind, provider.as_deref())
            };
            Ok(Value::Array(
                models
                    .iter()
                    .map(|model| serde_json::to_value(model).unwrap_or(Value::Null))
                    .collect(),
            ))
        }
        "hasConfiguredAuth" => {
            let provider = text(arg, "provider").unwrap_or_default();
            let id = text(arg, "id").unwrap_or_default();
            Ok(json!(match registry.find(&provider, &id) {
                Some(model) => registry.has_configured_auth(&model.model),
                None => registry.get_provider_auth_status(&provider).configured,
            }))
        }
        "getProviderAuthStatus" => {
            let status = registry.get_provider_auth_status(arg.as_str().unwrap_or_default());
            Ok(json!({
                "configured": status.configured,
                "source": status.source.map(|source| match source {
                    crate::core::provider_composer::AuthSource::Stored => "stored",
                    crate::core::provider_composer::AuthSource::Runtime => "runtime",
                    crate::core::provider_composer::AuthSource::Environment => "environment",
                    crate::core::provider_composer::AuthSource::Fallback => "fallback",
                    crate::core::provider_composer::AuthSource::ModelsJsonKey => "models_json_key",
                    crate::core::provider_composer::AuthSource::ModelsJsonCommand => {
                        "models_json_command"
                    }
                }),
                "label": status.label,
            }))
        }
        "getProviderDisplayName" => Ok(json!(
            registry.get_provider_display_name(arg.as_str().unwrap_or_default())
        )),
        "getError" => Ok(json!(registry.get_error())),
        other => Err(format!("Unknown host call \"models.{other}\"")),
    })?
}

fn model_type_arg(arg: &Value) -> Result<ModelType, String> {
    decode(
        arg.get("type").cloned().unwrap_or(Value::Null),
        "model type",
    )
}

pub(super) fn ui_call(
    shared: &Arc<ExtShared>,
    ui: &Arc<dyn ExtensionUIContext>,
    name: &str,
    arg: &Value,
) -> Option<Reply> {
    Some(match name {
        "setFooter" => {
            ui.update(UiUpdate::Footer(component_of(shared, arg)));
            Ok(Value::Null)
        }
        "setHeader" => {
            ui.update(UiUpdate::Header(component_of(shared, arg)));
            Ok(Value::Null)
        }
        "setEditorComponent" => {
            ui.update(UiUpdate::EditorComponent(component_of(shared, arg)));
            Ok(Value::Null)
        }
        "addAutocompleteProvider" => match component_of(shared, arg) {
            Some(component) => {
                ui.update(UiUpdate::AddAutocompleteProvider(component));
                Ok(Value::Null)
            }
            None => Err("addAutocompleteProvider needs a provider factory".to_owned()),
        },
        "setWorkingIndicator" => {
            let indicator = (!arg.is_null()).then(|| WorkingIndicator {
                frames: arg
                    .get("frames")
                    .filter(|frames| frames.is_array())
                    .map(string_array),
                interval: arg
                    .get("intervalMs")
                    .and_then(Value::as_f64)
                    .filter(|millis| *millis > 0.0)
                    .map(|millis| std::time::Duration::from_millis(millis as u64)),
            });
            ui.update(UiUpdate::WorkingIndicator(indicator));
            Ok(Value::Null)
        }
        "setToolsExpanded" => {
            ui.update(UiUpdate::ToolsExpanded(arg.as_bool().unwrap_or(false)));
            Ok(Value::Null)
        }
        "getToolsExpanded" => Ok(json!(ui.tools_expanded())),
        "onTerminalInput" => (|| {
            let handler = arg.as_u64().ok_or("Missing terminal input handler")?;
            let owner = shared.clone();
            let off = ui.terminal_input(Arc::new(move |data: &str| {
                let reply = render_invoke(&owner, handler, json!({ "data": data }))?;
                Some(TerminalInputResult {
                    consume: reply
                        .get("consume")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    data: text(&reply, "data"),
                })
            }));
            let off = Mutex::new(Some(off));
            let subscription = Subscription {
                remove: Box::new(move || {
                    if let Some(off) = off.lock().take() {
                        off();
                    }
                }),
            };
            Ok(json!(shared.keep(subscription)))
        })(),
        "customDone" => {
            if let Some(done) =
                handler_id(arg, "customId").and_then(|id| shared.reg.customs.lock().remove(&id))
            {
                let _ = done.send(arg.get("value").cloned().unwrap_or(Value::Null));
            }
            Ok(Value::Null)
        }
        "offTerminalInput" => {
            if let Some(id) = arg.as_u64() {
                shared.release(id);
            }
            Ok(Value::Null)
        }
        _ => return None,
    })
}

fn ui_custom(shared: &Arc<ExtShared>, scope: u64, arg: &Value) -> BridgeReply {
    let ctx = match shared.context(scope) {
        Ok(ctx) => ctx,
        Err(error) => return ready(Err(error)),
    };
    let Some(component) = component_of(shared, arg) else {
        return ready(Err("ui.custom needs a component factory".to_owned()));
    };
    let Some(custom_id) = handler_id(arg, "customId") else {
        return ready(Err("ui.custom needs a request id".to_owned()));
    };
    let options = arg.get("options").cloned().unwrap_or(Value::Null);
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<Value>();
    shared.reg.customs.lock().insert(custom_id, done_tx);
    let owner = shared.clone();
    pending(async move {
        let outcome = async {
            let ui = ctx.ui()?;
            let prompt = ui.prompt(UiRequest::Custom { component, options });
            tokio::pin!(prompt);
            tokio::select! {
                done = done_rx => Ok(done.unwrap_or(Value::Null)),
                response = &mut prompt => Ok(match response? {
                    UiResponse::Custom(value) => value
                        .downcast_ref::<Value>()
                        .cloned()
                        .unwrap_or(Value::Null),
                    UiResponse::Text(text) => Value::String(text),
                    UiResponse::Confirmed(confirmed) => Value::Bool(confirmed),
                    UiResponse::None => Value::Null,
                }),
            }
        }
        .await;
        owner.reg.customs.lock().remove(&custom_id);
        outcome
    })
}

pub(super) fn widget_component(shared: &Arc<ExtShared>, arg: &Value) -> Option<RenderComponent> {
    component_of(shared, arg)
}

fn hook_call(shared: &Arc<ExtShared>, name: &str, arg: &Value) -> BridgeReply {
    let Some(id) = handler_id(arg, "streamId") else {
        return ready(Err("Missing stream id".to_owned()));
    };
    let (hooks, model) = {
        let streams = shared.reg.streams.lock();
        match streams.get(&id) {
            Some(state) => (state.hooks.clone(), state.model.clone()),
            None => return ready(Ok(Value::Null)),
        }
    };
    let Some(hooks) = hooks else {
        return ready(Ok(Value::Null));
    };
    let payload = arg.get("payload").cloned().unwrap_or(Value::Null);
    let kind = name.to_owned();
    pending(async move {
        match kind.as_str() {
            "hooks.payload" => {
                let mut replaced = payload.clone();
                hooks
                    .on_payload(&mut replaced, &model)
                    .await
                    .map_err(|error| error.message)?;
                if replaced == payload {
                    Ok(Value::Null)
                } else {
                    Ok(json!({ "payload": replaced }))
                }
            }
            "hooks.response" => {
                let status = payload.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
                let headers = payload
                    .get("headers")
                    .and_then(Value::as_object)
                    .map(|headers| {
                        headers
                            .iter()
                            .map(|(key, value)| {
                                (key.clone(), value.as_str().unwrap_or_default().to_owned())
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let info = pixy_ai::utils::http::HttpResponseInfo { status, headers };
                hooks
                    .on_response(&info, &model)
                    .await
                    .map_err(|error| error.message)?;
                Ok(Value::Null)
            }
            _ => {
                hooks
                    .on_provider_stream_event(&payload, &model)
                    .await
                    .map_err(|error| error.message)?;
                Ok(Value::Null)
            }
        }
    })
}

struct JsClassifier {
    shared: Arc<ExtShared>,
    handler: u64,
}

impl ProviderClassifier for JsClassifier {
    fn classify(
        &self,
        model: Arc<ClassifierModel>,
        context: ClassifierContext,
        options: ClassifierOptions,
    ) -> BoxFuture<'static, ClassifierResult> {
        let shared = self.shared.clone();
        let handler = self.handler;
        async move {
            let mut stream = stream_options_json(&options.stream);
            stream.insert("hasSignal".into(), json!(options.stream.signal.is_some()));
            let payload = json!({
                "model": serde_json::to_value(&*model).unwrap_or(Value::Null),
                "context": serde_json::to_value(&context).unwrap_or(Value::Null),
                "options": Value::Object(stream),
            });
            let outcome = match shared.api().context() {
                Ok(ctx) => {
                    let scope = Scope {
                        signal: options.stream.signal.clone(),
                        ..Scope::of(ctx)
                    };
                    shared
                        .invoke(handler, scope, payload)
                        .await
                        .and_then(|value| decode::<ClassifierResult>(value, "classifier result"))
                }
                Err(error) => Err(error),
            };
            outcome.unwrap_or_else(|message| ClassifierResult {
                api: model.api.clone(),
                provider: model.provider.clone(),
                model: model.id.clone(),
                answers: IndexMap::new(),
                usage: None,
                response_id: None,
                stop_reason: OneShotStopReason::Error,
                error_message: Some(message),
                timestamp: timestamp_now(),
            })
        }
        .boxed()
    }
}

struct JsImages {
    shared: Arc<ExtShared>,
    handler: u64,
}

impl ProviderImages for JsImages {
    fn generate_images(
        &self,
        model: Arc<ImageModel>,
        context: ImagesContext,
        options: ImagesOptions,
    ) -> BoxFuture<'static, AssistantImages> {
        let shared = self.shared.clone();
        let handler = self.handler;
        async move {
            let mut stream = stream_options_json(&options.stream);
            stream.insert("hasSignal".into(), json!(options.stream.signal.is_some()));
            stream.insert("aspectRatio".into(), json!(options.aspect_ratio));
            stream.insert("size".into(), json!(options.size));
            let payload = json!({
                "model": serde_json::to_value(&*model).unwrap_or(Value::Null),
                "context": serde_json::to_value(&context).unwrap_or(Value::Null),
                "options": Value::Object(stream),
            });
            let outcome = match shared.api().context() {
                Ok(ctx) => {
                    let scope = Scope {
                        signal: options.stream.signal.clone(),
                        ..Scope::of(ctx)
                    };
                    shared
                        .invoke(handler, scope, payload)
                        .await
                        .and_then(|value| decode::<AssistantImages>(value, "images result"))
                }
                Err(error) => Err(error),
            };
            outcome.unwrap_or_else(|message| AssistantImages {
                api: model.api.clone(),
                provider: model.provider.clone(),
                model: model.id.clone(),
                output: Vec::new(),
                response_id: None,
                usage: None,
                stop_reason: OneShotStopReason::Error,
                error_message: Some(message),
                timestamp: timestamp_now(),
            })
        }
        .boxed()
    }
}

fn signal_arg(shared: &Arc<ExtShared>, scope: u64, arg: &Value) -> Option<CancellationToken> {
    let reference = arg.get("signal").filter(|value| value.is_object())?;
    let scope = handler_id(reference, "scope").unwrap_or(scope);
    super::bridge::signal_of(shared, scope, reference.get("source")?)
}

fn model_ref(arg: &Value) -> (String, String) {
    let model = arg.get("model").unwrap_or(&Value::Null);
    (
        text(model, "provider").unwrap_or_default(),
        text(model, "id").unwrap_or_default(),
    )
}

#[derive(Clone, Copy)]
enum StreamMode {
    Raw,
    Simple,
}

struct PreparedModelRequest {
    access: crate::core::model_runtime::OneShotAccess,
    configured: Arc<crate::core::model_config::ConfiguredModel>,
    extension_context: ExtensionContext,
    context: TranscriptContext,
    options: SimpleStreamOptions,
    raw_options: Option<JsonObject>,
}

impl PreparedModelRequest {
    async fn route(&mut self) -> Result<(), String> {
        if self.raw_options.is_some() || !is_virtual_model(&self.configured.api) {
            return Ok(());
        }
        let runtime = super::bridge::model_runtime(&self.extension_context)?;
        let pending =
            runtime
                .lock()
                .begin_direct_route(&self.configured, &self.context, &self.options)?;
        let (name, route) = pending.wait().await?;
        let runtime = super::bridge::model_runtime(&self.extension_context)?;
        let runtime = runtime.lock();
        let route = runtime.finish_route(&name, route)?;
        self.options =
            direct_stream_options(&self.configured, &route, std::mem::take(&mut self.options));
        self.access = runtime.one_shot_access(&route.model.provider);
        self.configured = route.model;
        Ok(())
    }
}

fn prepare_model_request(
    shared: &Arc<ExtShared>,
    scope: u64,
    arg: &Value,
    signal: Option<CancellationToken>,
    mode: StreamMode,
) -> Result<PreparedModelRequest, String> {
    let ctx = shared.context(scope)?;
    let (provider, id) = model_ref(arg);
    let (access, configured) = ctx.with_model_registry(|registry| {
        (
            registry.one_shot_access(&provider),
            registry.find(&provider, &id),
        )
    })?;
    let Some(configured) = configured else {
        return Err(format!("Unknown model \"{provider}/{id}\""));
    };
    let context: TranscriptContext = decode(
        arg.get("context").cloned().unwrap_or(Value::Null),
        "context",
    )?;
    let raw_options = arg.get("options").cloned().unwrap_or_else(|| json!({}));
    let (mut options, raw_options) = match mode {
        StreamMode::Raw => (
            SimpleStreamOptions {
                stream: decode(raw_options.clone(), "stream options")?,
                ..Default::default()
            },
            Some(decode(raw_options, "stream options")?),
        ),
        StreamMode::Simple => (decode(raw_options, "stream options")?, None),
    };
    options.stream.signal = signal;
    Ok(PreparedModelRequest {
        access,
        configured,
        extension_context: ctx,
        context,
        options,
        raw_options,
    })
}

fn models_complete(shared: &Arc<ExtShared>, scope: u64, arg: &Value) -> BridgeReply {
    let request = match prepare_model_request(
        shared,
        scope,
        arg,
        signal_arg(shared, scope, arg),
        StreamMode::Simple,
    ) {
        Ok(request) => request,
        Err(error) => return ready(Err(error)),
    };
    pending(async move {
        let prepared = request
            .access
            .prepare_request(request.configured, request.options, None)
            .await
            .map_err(|error| error.message)?;
        let stream = prepared
            .start(request.context)
            .map_err(|error| error.message)?;
        let message = stream.result().await.map_err(|error| error.message)?;
        serde_json::to_value(&message).map_err(|error| error.to_string())
    })
}

fn models_stream_start(
    shared: &Arc<ExtShared>,
    scope: u64,
    arg: &Value,
    mode: StreamMode,
) -> BridgeReply {
    let cancel = signal_arg(shared, scope, arg)
        .map_or_else(CancellationToken::new, |signal| signal.child_token());
    let mut request = match prepare_model_request(shared, scope, arg, Some(cancel.clone()), mode) {
        Ok(request) => request,
        Err(error) => return ready(Err(error)),
    };
    let shared = shared.clone();
    pending(async move {
        request.route().await?;
        let prepared = request
            .access
            .prepare_request(request.configured, request.options, None)
            .await
            .map_err(|error| error.message)?;
        if shared.with_scope(scope, |_| ()).is_none() {
            cancel.cancel();
            return Err("The model stream is no longer available".to_owned());
        }
        let stream = match request.raw_options {
            Some(options) => prepared.start_raw(request.context, options),
            None => prepared.start(request.context),
        }
        .map_err(|error| error.message)?;
        let id = shared.reg.next_model_stream.fetch_add(1, Ordering::Relaxed) + 1;
        let entry = Arc::new(ModelStreamEntry {
            scope,
            stream: tokio::sync::Mutex::new(stream),
            cancel,
        });
        if shared
            .with_scope(scope, |_| {
                shared.reg.model_streams.lock().insert(id, entry.clone());
            })
            .is_none()
        {
            entry.cancel.cancel();
            return Err("The model stream is no longer available".to_owned());
        }
        Ok(json!({ "id": id }))
    })
}

fn models_stream_next(shared: &Arc<ExtShared>, arg: &Value) -> BridgeReply {
    let id = arg.get("id").and_then(Value::as_u64).unwrap_or_default();
    let Some(entry) = shared.reg.model_streams.lock().get(&id).cloned() else {
        return ready(Err("The model stream is no longer available".to_owned()));
    };
    let shared = shared.clone();
    pending(async move {
        let mut stream = entry.stream.lock().await;
        match futures::StreamExt::next(&mut *stream).await {
            Some(event) => Ok(json!({
                "event": serde_json::to_value(&event).map_err(|error| error.to_string())?,
            })),
            None => {
                shared.reg.model_streams.lock().remove(&id);
                let message = stream.result().await.map_err(|error| error.message)?;
                Ok(json!({
                    "done": true,
                    "result": serde_json::to_value(&message).map_err(|error| error.to_string())?,
                }))
            }
        }
    })
}

fn models_classify(shared: &Arc<ExtShared>, scope: u64, arg: &Value) -> BridgeReply {
    let ctx = match shared.context(scope) {
        Ok(ctx) => ctx,
        Err(error) => return ready(Err(error)),
    };
    let (provider, id) = model_ref(arg);
    let found = ctx.with_model_registry(|registry| {
        (
            registry.one_shot_access(&provider),
            registry.get_model_of_type(ModelType::Classifier, &provider, &id),
        )
    });
    let (access, Some(AnyModel::Classifier(model))) = (match found {
        Ok(found) => found,
        Err(error) => return ready(Err(error)),
    }) else {
        return ready(Err(format!("Unknown classifier model \"{provider}/{id}\"")));
    };
    let context: ClassifierContext = match decode(
        arg.get("context").cloned().unwrap_or(Value::Null),
        "classifier context",
    ) {
        Ok(context) => context,
        Err(error) => return ready(Err(error)),
    };
    let mut options: ClassifierOptions = match decode(
        arg.get("options").cloned().unwrap_or_else(|| json!({})),
        "classifier options",
    ) {
        Ok(options) => options,
        Err(error) => return ready(Err(error)),
    };
    options.stream.signal = signal_arg(shared, scope, arg);
    pending(async move {
        let result = access.classify(model, context, options).await;
        serde_json::to_value(&result).map_err(|error| error.to_string())
    })
}

fn models_auth(
    shared: &Arc<ExtShared>,
    scope: u64,
    arg: &Value,
    provider_only: bool,
) -> BridgeReply {
    let ctx = match shared.context(scope) {
        Ok(ctx) => ctx,
        Err(error) => return ready(Err(error)),
    };
    let (provider, id) = if provider_only {
        (arg.as_str().unwrap_or_default().to_owned(), String::new())
    } else {
        model_ref(arg)
    };
    let found = ctx.with_model_registry(|registry| {
        (
            registry.one_shot_access(&provider),
            registry.find(&provider, &id),
        )
    });
    let (access, configured) = match found {
        Ok(found) => found,
        Err(error) => return ready(Err(error)),
    };
    if provider_only {
        return pending(
            async move { Ok(access.api_key().await.map_or(Value::Null, Value::String)) },
        );
    }
    let Some(configured) = configured else {
        return ready(Ok(
            json!({ "ok": false, "error": format!("Unknown model \"{provider}/{id}\"") }),
        ));
    };
    pending(async move {
        let outcome = access
            .prepare_request(configured, SimpleStreamOptions::default(), None)
            .await;
        Ok(match outcome {
            Ok(prepared) => {
                let headers: Map<String, Value> = prepared
                    .options
                    .stream
                    .headers
                    .iter()
                    .map(|(key, value)| {
                        (
                            key.clone(),
                            value.clone().map_or(Value::Null, Value::String),
                        )
                    })
                    .collect();
                json!({
                    "ok": true,
                    "apiKey": prepared.options.stream.api_key,
                    "headers": headers,
                    "baseUrl": prepared.model.base_url,
                    "env": prepared.options.stream.env,
                })
            }
            Err(error) => json!({ "ok": false, "error": error.message }),
        })
    })
}

fn models_publish(shared: &Arc<ExtShared>, arg: &Value) -> BridgeReply {
    let Some(token) = arg.get("publisher").and_then(Value::as_u64) else {
        return ready(Err(
            "publish is only available while a refresh runs".to_owned()
        ));
    };
    let Some((provider, store)) = shared.reg.publishers.lock().get(&token).cloned() else {
        return ready(Err(
            "publish is only available while a refresh runs".to_owned()
        ));
    };
    let models = match arg.get("models") {
        Some(Value::Array(models)) => models.clone(),
        _ => return ready(Err("publish needs an array of models".to_owned())),
    };
    if let Err(error) = serde_json::from_value::<Vec<ModelsJsonModel>>(Value::Array(models.clone()))
    {
        return ready(Err(format!("Invalid published models: {error}")));
    }
    pending(async move {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |elapsed| elapsed.as_secs_f64() * 1000.0);
        store
            .write(
                &crate::core::model_runtime::extension_store_key(&provider),
                crate::core::models_store::ModelsStoreEntry {
                    models,
                    last_modified: Some(now),
                    checked_at: Some(now),
                    etag: None,
                },
                pixy_ai::auth::types::AuthOperationOptions::default(),
            )
            .await
            .map_err(|error| error.message)?;
        Ok(Value::Bool(true))
    })
}
