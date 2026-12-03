mod client;
mod credentials;
mod error;
mod eventstream;
mod request;
pub(crate) mod sigv4;
mod streaming;

use std::{sync::Arc, time::Instant};

use bytes::Bytes;
use futures::StreamExt;
use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::{
    models::apply_stream_auth,
    session_resources::SessionResources,
    types::{
        AssistantMessageEventStream, JsonObject, Model, SharedAssistantMessage,
        SimpleStreamOptions, StopReason, StreamError, StreamOptions, ThinkingLevel,
        TranscriptContext,
    },
    utils::{
        event_stream::now_ms,
        http::{Fetch, fetch_for_options, fetch_for_options_without_redirects},
        provider_retry::abortable,
        text::get_system_message_text,
        transcript::{get_current_tools, resolve_transcript},
    },
};

use super::{
    openai_responses_shared::{append_diagnostic, finish_stream, json_stringify, new_output},
    simple_options::{clamp_max_tokens_to_context, thinking_budget_for_level},
    strict_tool_limits::is_strict_tool_limit_error,
};
use client::{Call, custom_headers, resolve_auth, resolve_client_config, resolve_target, send};
use error::BedrockError;
use request::Environments;

use eventstream::FrameDecoder;
use request::{
    build_additional_model_request_fields, build_system_prompt, convert_messages,
    convert_tool_config, is_anthropic_claude_model, resolve_cache_retention,
    supports_adaptive_thinking,
};
use streaming::Reader;

const API: &str = "bedrock-converse-stream";
const REQUEST_MEMBERS: [&str; 12] = [
    "messages",
    "system",
    "inferenceConfig",
    "toolConfig",
    "guardrailConfig",
    "additionalModelRequestFields",
    "promptVariables",
    "additionalModelResponseFieldPaths",
    "requestMetadata",
    "performanceConfig",
    "serviceTier",
    "outputConfig",
];

#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BedrockOptions {
    #[serde(flatten)]
    pub stream: StreamOptions,
    pub region: Option<String>,
    pub profile: Option<String>,
    pub tool_choice: Option<Value>,
    pub reasoning: Option<ThinkingLevel>,
    pub thinking_budgets: IndexMap<ThinkingLevel, i64>,
    pub interleaved_thinking: Option<bool>,
    pub thinking_display: Option<String>,
    pub request_metadata: Option<JsonObject>,
    pub bearer_token: Option<String>,
}

pub fn stream(
    mut model: Arc<Model>,
    context: TranscriptContext,
    mut options: BedrockOptions,
) -> AssistantMessageEventStream {
    let started = Instant::now();
    let (events, receiver) = AssistantMessageEventStream::channel();
    tokio::spawn(async move {
        let resources = options
            .stream
            .session_resources
            .clone()
            .or_else(|| {
                options
                    .stream
                    .auth
                    .as_ref()
                    .map(|models| models.session_resources().clone())
            })
            .unwrap_or_default();
        let auth = apply_stream_auth(&mut model, &mut options.stream).await;
        let output = new_output(&model, API, None);
        let mut session = Session {
            model: &model,
            options: &options,
            resources: &resources,
            output: &output,
            reader: Reader::new(&model, &output, &events),
            request_id: None,
        };
        let result = match auth {
            Ok(()) => session.run(context).await,
            Err(error) => Err(BedrockError::from(error)),
        };
        let result = result.map_err(|error| {
            session.reader.flush_open_blocks();
            let aborted = options
                .stream
                .signal
                .as_ref()
                .is_some_and(|signal| signal.is_cancelled());
            if !aborted {
                output.update(|output| error.diagnostic(session.request_id.as_deref(), output));
            }
            StreamError::new(error.format())
        });
        drop(session);
        finish_stream(output, events, &options.stream, started, result);
    });
    receiver
}

pub fn stream_simple(
    model: Arc<Model>,
    context: TranscriptContext,
    options: SimpleStreamOptions,
) -> Result<AssistantMessageEventStream, StreamError> {
    let SimpleStreamOptions {
        stream: mut base,
        tool_choice,
        reasoning,
        thinking_budgets,
    } = options;
    let max_tokens = clamp_max_tokens_to_context(
        &model,
        &context,
        base.max_tokens.unwrap_or(model.max_tokens),
    );
    base.max_tokens = Some(max_tokens);
    let mut options = BedrockOptions {
        stream: base,
        tool_choice,
        ..Default::default()
    };
    let Some(level) = reasoning.filter(|level| *level != ThinkingLevel::Off) else {
        return Ok(stream(model, context, options));
    };
    options.reasoning = Some(level);
    if is_anthropic_claude_model(&model) && !supports_adaptive_thinking(&model.id, &model.name) {
        let budget = thinking_budget_for_level(level, &thinking_budgets).unwrap_or_default();
        let capped = (max_tokens + budget).min(model.max_tokens);
        let budget = if capped <= budget {
            budget.min((capped - 1024).max(0))
        } else {
            budget
        };
        let capped = clamp_max_tokens_to_context(&model, &context, capped);
        options.stream.max_tokens = Some(capped);
        let key = if matches!(level, ThinkingLevel::Xhigh | ThinkingLevel::Max) {
            ThinkingLevel::High
        } else {
            level
        };
        let mut budgets = thinking_budgets;
        budgets.insert(key, budget.min((capped - 1024).max(0)));
        options.thinking_budgets = budgets;
    } else {
        options.thinking_budgets = thinking_budgets;
    }
    Ok(stream(model, context, options))
}

fn build_command(
    model: &Model,
    context: &TranscriptContext,
    options: &BedrockOptions,
    system_prompt: Option<&str>,
    tool_config: Option<Value>,
) -> Result<Value, StreamError> {
    let env = &options.stream.env;
    let retention = resolve_cache_retention(options.stream.cache_retention, env);
    let max_tokens = options
        .stream
        .max_tokens
        .or_else(|| is_anthropic_claude_model(model).then_some(model.max_tokens));
    let mut inference = Map::new();
    if let Some(max_tokens) = max_tokens {
        inference.insert("maxTokens".into(), json!(max_tokens));
    }
    if let Some(temperature) = options.stream.temperature {
        inference.insert("temperature".into(), json!(temperature));
    }
    let mut command = Map::new();
    command.insert("modelId".into(), json!(model.id));
    command.insert(
        "messages".into(),
        Value::Array(convert_messages(context, model, retention, env)?),
    );
    if let Some(system) = build_system_prompt(system_prompt, model, retention, env) {
        command.insert("system".into(), system);
    }
    command.insert("inferenceConfig".into(), Value::Object(inference));
    if let Some(config) = tool_config {
        command.insert("toolConfig".into(), config);
    }
    if let Some(fields) = build_additional_model_request_fields(model, options) {
        command.insert("additionalModelRequestFields".into(), fields);
    }
    if let Some(metadata) = &options.request_metadata {
        command.insert("requestMetadata".into(), Value::Object(metadata.clone()));
    }
    Ok(Value::Object(command))
}

fn serialize_body(command: &Value) -> Value {
    let mut body = Map::new();
    for member in REQUEST_MEMBERS {
        if let Some(value) = command.get(member).filter(|value| !value.is_null()) {
            body.insert(member.into(), value.clone());
        }
    }
    Value::Object(body)
}

fn diagnostic(output: &SharedAssistantMessage, message: &str) {
    output.update(|output| {
        append_diagnostic(
            output,
            json!({
                "type": "bedrock_strict_tools_fallback",
                "timestamp": now_ms(),
                "error": {"message": message},
                "details": {"reason": "strict_tool_limits_exceeded"},
            }),
        );
    });
}

fn exception_name(event_type: &str) -> Option<&'static str> {
    Some(match event_type {
        "internalServerException" => "InternalServerException",
        "modelStreamErrorException" => "ModelStreamErrorException",
        "validationException" => "ValidationException",
        "throttlingException" => "ThrottlingException",
        "serviceUnavailableException" => "ServiceUnavailableException",
        _ => return None,
    })
}

struct Session<'a> {
    model: &'a Model,
    options: &'a BedrockOptions,
    resources: &'a SessionResources,
    output: &'a SharedAssistantMessage,
    reader: Reader<'a>,
    request_id: Option<String>,
}

impl Session<'_> {
    async fn run(&mut self, context: TranscriptContext) -> Result<(), BedrockError> {
        let model = self.model;
        let options = self.options;
        let base = &options.stream;
        let signal = base.signal.as_ref();
        let normalized = resolve_transcript(context, false);
        let config = resolve_client_config(model, options);
        let environments = Environments::of(options);
        let headers = custom_headers(&base.headers);
        let fetch: &dyn Fetch = match base.fetch.as_deref() {
            Some(fetch) => fetch,
            None => &fetch_for_options(base)?,
        };
        let credential_fetch: &dyn Fetch = match base.fetch.as_deref() {
            Some(fetch) => fetch,
            None => &fetch_for_options_without_redirects(base)?,
        };
        let system_prompt = match normalized.messages.first() {
            Some(crate::types::Message::System(message)) => Some(get_system_message_text(message)),
            _ => None,
        };
        let supports_strict = model
            .compat
            .as_ref()
            .and_then(|compat| compat.supports_strict_mode)
            .unwrap_or(false);
        let session_id = base.session_id.as_deref();
        let mut disable_preferred =
            session_id.is_some_and(|session| self.resources.strict_exceeded(session));
        let response = loop {
            let tools = convert_tool_config(
                &get_current_tools(&normalized.messages),
                options.tool_choice.as_ref(),
                supports_strict,
                disable_preferred,
            )?;
            let mut command = build_command(
                model,
                &normalized,
                options,
                system_prompt.as_deref(),
                tools.config,
            )?;
            if let Some(hooks) = &base.hooks {
                hooks.on_payload(&mut command, model).await?;
            }
            let body = serialize_body(&command);
            let model_id = command["modelId"].as_str().unwrap_or(&model.id).to_owned();
            let target = resolve_target(&config, &environments)?;
            let auth = resolve_auth(
                &config,
                &environments,
                credential_fetch,
                signal,
                &target.region,
                self.resources,
            )
            .await?;
            let call = Call {
                target: &target,
                model_id: &model_id,
                body: Bytes::from(json_stringify(&body)),
                headers: &headers,
                identity: &base.identity,
                auth: &auth,
                fetch,
                signal,
            };
            match send(&call, &body).await {
                Ok(response) => break response,
                Err(error) => {
                    let cancelled = signal.is_some_and(|signal| signal.is_cancelled());
                    if cancelled
                        || disable_preferred
                        || !tools.has_preferred_strict_tools
                        || !error.service
                        || error.name != "ValidationException"
                        || !is_strict_tool_limit_error(&error.message)
                    {
                        return Err(error);
                    }
                    disable_preferred = true;
                    if let Some(session) = session_id {
                        self.resources.mark_strict_exceeded(session);
                    }
                    diagnostic(self.output, &error.message);
                }
            }
        };
        self.request_id = error::normalize_diagnostic_value(
            response
                .info
                .headers
                .get("x-amzn-requestid")
                .map(String::as_str),
        );
        if let Some(hooks) = &base.hooks {
            hooks.on_response(&response.info, model).await?;
        }
        self.read_stream(response.body).await?;
        if signal.is_some_and(|signal| signal.is_cancelled()) {
            return Err(BedrockError::plain("Request was aborted"));
        }
        let (stop_reason, message) = self
            .output
            .read(|output| (output.stop_reason, output.error_message.clone()));
        match stop_reason {
            StopReason::Pending => {
                return Err(BedrockError::plain(
                    "Bedrock stream ended without a stop reason",
                ));
            }
            StopReason::Error | StopReason::Aborted => {
                return Err(BedrockError::plain(
                    message
                        .filter(|message| !message.is_empty())
                        .unwrap_or_else(|| "An unknown error occurred".into()),
                ));
            }
            _ => {}
        }
        self.reader.flush_open_blocks();
        Ok(())
    }

    async fn read_stream(
        &mut self,
        body: Option<crate::utils::http::HttpBody>,
    ) -> Result<(), BedrockError> {
        let signal = self.options.stream.signal.as_ref();
        let Some(mut body) = body else {
            return Ok(());
        };
        let mut decoder = FrameDecoder::default();
        loop {
            let chunk = abortable(signal, body.next())
                .await
                .map_err(|_| BedrockError::aborted())?;
            match chunk {
                Some(Ok(bytes)) => decoder.push(&bytes),
                Some(Err(error)) => return Err(error.into()),
                None => break,
            }
            while let Some(frame) = decoder.next_message().map_err(BedrockError::plain)? {
                self.handle_frame(frame).await?;
            }
        }
        if decoder.has_partial() {
            return Err(BedrockError::plain("Truncated event message received."));
        }
        Ok(())
    }

    async fn handle_frame(&mut self, frame: eventstream::FrameMessage) -> Result<(), BedrockError> {
        let header = |name: &str| frame.headers.get(name).cloned().unwrap_or_default();
        let hooks = self.options.stream.hooks.clone();
        match header(":message-type").as_str() {
            "error" => {
                let message = header(":error-message");
                Err(BedrockError {
                    name: header(":error-code"),
                    message: if message.is_empty() {
                        "UnknownError".into()
                    } else {
                        message
                    },
                    ..BedrockError::default()
                })
            }
            "exception" => {
                let code = header(":exception-type");
                let Some(name) = exception_name(&code) else {
                    return Err(BedrockError {
                        name: code,
                        message: String::from_utf8_lossy(&frame.payload).into_owned(),
                        ..BedrockError::default()
                    });
                };
                let payload: Value = serde_json::from_slice(&frame.payload).unwrap_or(Value::Null);
                if let Some(hooks) = &hooks {
                    hooks
                        .on_provider_stream_event(&json!({ code.clone(): payload }), self.model)
                        .await?;
                }
                let message = ["message", "Message"]
                    .iter()
                    .find_map(|key| payload[*key].as_str())
                    .unwrap_or("Unknown");
                Err(BedrockError::service(name, message))
            }
            "event" => {
                let event_type = header(":event-type");
                let payload: Value = serde_json::from_slice(&frame.payload)
                    .map_err(|error| BedrockError::plain(error.to_string()))?;
                if !matches!(
                    event_type.as_str(),
                    "messageStart"
                        | "contentBlockStart"
                        | "contentBlockDelta"
                        | "contentBlockStop"
                        | "messageStop"
                        | "metadata"
                ) {
                    return Ok(());
                }
                if let Some(hooks) = &hooks {
                    hooks
                        .on_provider_stream_event(
                            &json!({ event_type.clone(): payload }),
                            self.model,
                        )
                        .await?;
                }
                self.reader.handle(&event_type, &payload)?;
                if event_type == "messageStart" {
                    self.reader.events.settle().await;
                }
                Ok(())
            }
            other => Err(BedrockError::plain(format!(
                "Unrecognizable event type: {other}"
            ))),
        }
    }
}
