use std::sync::Arc;

use futures::StreamExt;
use pixy_ai::{
    models::{
        ApiStreamOptions, CreateModelsOptions, Models, ModelsRequestTransforms, create_models,
    },
    providers::faux::{
        FauxAssistantMessageOptions, FauxModelDefinition, FauxProviderHandle, FauxRequest,
        FauxResponseStep, RegisterFauxProviderOptions, faux_assistant_message, faux_provider,
        faux_text, faux_thinking, faux_tool_call,
    },
    types::{
        AssistantMessage, AssistantMessageEvent, CacheRetention, Context, Message, Model,
        StopReason, StreamError, StreamOptions,
    },
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

fn registration(options: RegisterFauxProviderOptions) -> (FauxProviderHandle, Arc<Models>) {
    let faux = faux_provider(options);
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(faux.provider.clone());
    (faux, Arc::new(models))
}

fn context(value: Value) -> Context {
    serde_json::from_value(value).expect("context")
}

fn hello() -> Context {
    context(json!({"messages": [{"role": "user", "content": "hi", "timestamp": 0}]}))
}

fn message(text: &str) -> FauxResponseStep {
    faux_assistant_message(text, Default::default()).into()
}

fn stream_options(update: impl FnOnce(&mut StreamOptions)) -> ApiStreamOptions {
    let mut options = ApiStreamOptions::default();
    update(&mut options.stream);
    options
}

async fn complete_with(
    models: &Arc<Models>,
    model: Arc<Model>,
    context: Context,
    options: ApiStreamOptions,
) -> AssistantMessage {
    models
        .complete(model, context, options, ModelsRequestTransforms::default())
        .await
        .expect("complete")
        .read(AssistantMessage::clone)
}

async fn complete(
    models: &Arc<Models>,
    faux: &FauxProviderHandle,
    context: Context,
) -> AssistantMessage {
    complete_with(
        models,
        faux.get_model(None).expect("model"),
        context,
        ApiStreamOptions::default(),
    )
    .await
}

async fn events_of(
    models: &Arc<Models>,
    faux: &FauxProviderHandle,
    options: ApiStreamOptions,
) -> Vec<AssistantMessageEvent> {
    let stream = models.stream(
        faux.get_model(None).expect("model"),
        hello(),
        options,
        ModelsRequestTransforms::default(),
    );
    stream.collect().await
}

fn kinds(events: &[AssistantMessageEvent]) -> Vec<String> {
    events
        .iter()
        .map(|event| {
            serde_json::to_value(event).expect("event")["type"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
        .collect()
}

fn as_message(message: &AssistantMessage) -> Value {
    serde_json::to_value(Message::Assistant(Arc::new(message.clone()))).expect("message")
}

fn content_json(message: &AssistantMessage) -> Value {
    serde_json::to_value(&message.content).expect("content")
}

#[tokio::test]
async fn registers_a_custom_provider_and_estimates_usage() {
    let (faux, models) = registration(Default::default());
    faux.set_responses(vec![message("hello world")]);
    let response = complete(
        &models,
        &faux,
        context(json!({
            "systemPrompt": "Be concise.",
            "messages": [{"role": "user", "content": "hi there", "timestamp": 0}],
        })),
    )
    .await;
    assert_eq!(
        content_json(&response),
        json!([{"type": "text", "text": "hello world"}])
    );
    assert!(response.usage.input > 0);
    assert!(response.usage.output > 0);
    assert_eq!(
        response.usage.total_tokens,
        response.usage.input + response.usage.output
    );
    assert_eq!(faux.state().call_count, 1);
}

#[tokio::test]
async fn supports_helper_blocks_for_text_thinking_and_tool_calls() {
    let (faux, models) = registration(Default::default());
    faux.set_responses(vec![
        faux_assistant_message(
            vec![
                faux_thinking("think"),
                faux_tool_call("echo", json!({"text": "hi"}), None),
                faux_text("done"),
            ],
            FauxAssistantMessageOptions {
                stop_reason: Some(StopReason::ToolUse),
                ..Default::default()
            },
        )
        .into(),
    ]);
    let response = complete(&models, &faux, hello()).await;
    let content = content_json(&response);
    assert_eq!(content[0], json!({"type": "thinking", "thinking": "think"}));
    assert_eq!(content[1]["type"], "toolCall");
    assert!(content[1]["id"].is_string());
    assert_eq!(content[1]["name"], "echo");
    assert_eq!(content[1]["arguments"], json!({"text": "hi"}));
    assert_eq!(content[2], json!({"type": "text", "text": "done"}));
    assert_eq!(response.stop_reason, StopReason::ToolUse);
}

#[tokio::test]
async fn supports_multiple_models_with_per_model_reasoning_and_model_aware_factories() {
    let (faux, models) = registration(RegisterFauxProviderOptions {
        models: vec![
            FauxModelDefinition {
                id: "faux-fast".into(),
                name: Some("Faux Fast".into()),
                reasoning: Some(false),
                ..Default::default()
            },
            FauxModelDefinition {
                id: "faux-thinker".into(),
                name: Some("Faux Thinker".into()),
                reasoning: Some(true),
                ..Default::default()
            },
        ],
        ..Default::default()
    });
    let factory = FauxResponseStep::Factory(Arc::new(|request: FauxRequest| {
        Box::pin(async move {
            Ok(faux_assistant_message(
                format!("{}:{}", request.model.id, request.model.reasoning),
                Default::default(),
            ))
        })
    }));
    faux.set_responses(vec![factory.clone(), factory]);
    let ids: Vec<&str> = faux.models.iter().map(|model| model.id.as_str()).collect();
    assert_eq!(ids, ["faux-fast", "faux-thinker"]);
    assert!(Arc::ptr_eq(
        &faux.get_model(None).expect("first"),
        &faux.models[0]
    ));
    assert!(!faux.get_model(Some("faux-fast")).expect("fast").reasoning);
    assert!(
        faux.get_model(Some("faux-thinker"))
            .expect("thinker")
            .reasoning
    );
    let fast = complete_with(
        &models,
        faux.get_model(Some("faux-fast")).expect("fast"),
        hello(),
        ApiStreamOptions::default(),
    )
    .await;
    let thinker = complete_with(
        &models,
        faux.get_model(Some("faux-thinker")).expect("thinker"),
        hello(),
        ApiStreamOptions::default(),
    )
    .await;
    assert_eq!(
        content_json(&fast),
        json!([{"type": "text", "text": "faux-fast:false"}])
    );
    assert_eq!(
        content_json(&thinker),
        json!([{"type": "text", "text": "faux-thinker:true"}])
    );
}

#[tokio::test]
async fn rewrites_api_provider_and_model_on_returned_messages() {
    let (faux, models) = registration(RegisterFauxProviderOptions {
        api: Some("faux:test".into()),
        provider: Some("faux-provider".into()),
        models: vec![FauxModelDefinition {
            id: "faux-model".into(),
            ..Default::default()
        }],
        ..Default::default()
    });
    faux.set_responses(vec![message("hello")]);
    let response = complete(&models, &faux, hello()).await;
    assert_eq!(
        (
            response.api.as_str(),
            response.provider.as_str(),
            response.model.as_str()
        ),
        ("faux:test", "faux-provider", "faux-model")
    );
}

#[tokio::test]
async fn consumes_queued_responses_in_order_and_errors_when_exhausted() {
    let (faux, models) = registration(Default::default());
    faux.set_responses(vec![message("first"), message("second")]);
    let first = complete(&models, &faux, hello()).await;
    let second = complete(&models, &faux, hello()).await;
    let exhausted = complete(&models, &faux, hello()).await;
    assert_eq!(
        content_json(&first),
        json!([{"type": "text", "text": "first"}])
    );
    assert_eq!(
        content_json(&second),
        json!([{"type": "text", "text": "second"}])
    );
    assert_eq!(exhausted.stop_reason, StopReason::Error);
    assert_eq!(
        exhausted.error_message.as_deref(),
        Some("No more faux responses queued")
    );
    assert_eq!(faux.get_pending_response_count(), 0);
    assert_eq!(faux.state().call_count, 3);
}

#[tokio::test]
async fn can_replace_and_append_queued_responses() {
    let (faux, models) = registration(Default::default());
    let text = |response: &AssistantMessage| content_json(response)[0]["text"].clone();
    faux.set_responses(vec![message("first")]);
    assert_eq!(text(&complete(&models, &faux, hello()).await), "first");
    assert_eq!(faux.get_pending_response_count(), 0);
    faux.set_responses(vec![message("second")]);
    assert_eq!(faux.get_pending_response_count(), 1);
    assert_eq!(text(&complete(&models, &faux, hello()).await), "second");
    faux.append_responses(vec![message("third"), message("fourth")]);
    assert_eq!(faux.get_pending_response_count(), 2);
    assert_eq!(text(&complete(&models, &faux, hello()).await), "third");
    assert_eq!(text(&complete(&models, &faux, hello()).await), "fourth");
    assert_eq!(faux.get_pending_response_count(), 0);
}

#[tokio::test]
async fn supports_async_response_factories() {
    let (faux, models) = registration(Default::default());
    faux.set_responses(vec![FauxResponseStep::Factory(Arc::new(
        |request: FauxRequest| {
            Box::pin(async move {
                Ok(faux_assistant_message(
                    format!(
                        "{}:{}",
                        request.context.messages.len(),
                        request.state.call_count
                    ),
                    Default::default(),
                ))
            })
        },
    ))]);
    let response = complete(&models, &faux, hello()).await;
    assert_eq!(
        content_json(&response),
        json!([{"type": "text", "text": "1:1"}])
    );
}

#[tokio::test]
async fn emits_an_error_when_a_response_factory_throws() {
    let (faux, models) = registration(Default::default());
    faux.set_responses(vec![FauxResponseStep::Factory(Arc::new(
        |_: FauxRequest| Box::pin(async { Err(StreamError::new("boom")) }),
    ))]);
    let events = events_of(&models, &faux, ApiStreamOptions::default()).await;
    assert_eq!(events.len(), 1);
    match &events[0] {
        AssistantMessageEvent::Error { error, .. } => error.read(|error| {
            assert_eq!(error.stop_reason, StopReason::Error);
            assert_eq!(error.error_message.as_deref(), Some("boom"));
        }),
        _ => panic!("expected an error event"),
    }
}

#[tokio::test]
async fn rejects_a_queued_response_without_a_terminal_stop_reason() {
    let (faux, models) = registration(Default::default());
    faux.set_responses(vec![
        faux_assistant_message(
            "partial",
            FauxAssistantMessageOptions {
                stop_reason: Some(StopReason::Pending),
                ..Default::default()
            },
        )
        .into(),
    ]);
    let events = events_of(&models, &faux, ApiStreamOptions::default()).await;
    assert!(!kinds(&events).contains(&"done".to_owned()));
    match events.last() {
        Some(AssistantMessageEvent::Error { error, .. }) => error.read(|error| {
            assert_eq!(error.stop_reason, StopReason::Error);
            assert_eq!(
                error.error_message.as_deref(),
                Some("Faux response ended without a stop reason")
            );
        }),
        _ => panic!("expected a terminal error event"),
    }
}

#[tokio::test]
async fn estimates_prompt_and_output_tokens_from_serialized_context() {
    let (faux, models) = registration(Default::default());
    faux.set_responses(vec![message("done")]);
    let tool = json!({
        "name": "echo",
        "description": "Echo back text",
        "parameters": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]},
    });
    let prior = as_message(&faux_assistant_message("prior", Default::default()));
    let response = complete(
        &models,
        &faux,
        context(json!({
            "systemPrompt": "sys",
            "messages": [
                {"role": "user", "content": [
                    {"type": "text", "text": "hello"},
                    {"type": "image", "mimeType": "image/png", "data": "abcd"},
                ], "timestamp": 1},
                prior,
                {"role": "toolResult", "toolCallId": "tool-1", "toolName": "echo",
                 "content": [{"type": "text", "text": "tool out"}], "isError": false, "timestamp": 2},
            ],
            "tools": [tool],
        })),
    )
    .await;
    let prompt = [
        format!("system:sys\ntool+:{tool}"),
        "user:hello\n[image:image/png:4]".to_owned(),
        "assistant:prior".to_owned(),
        "toolResult:echo\ntool out".to_owned(),
    ]
    .join("\n\n");
    let expected_prompt = prompt.encode_utf16().count().div_ceil(4) as i64;
    let expected_output = "done".len().div_ceil(4) as i64;
    assert_eq!(response.usage.input, expected_prompt);
    assert_eq!(response.usage.output, expected_output);
    assert_eq!(response.usage.cache_read, 0);
    assert_eq!(response.usage.cache_write, 0);
    assert_eq!(
        response.usage.total_tokens,
        expected_prompt + expected_output
    );
}

fn cached(session: &str) -> ApiStreamOptions {
    let session = session.to_owned();
    stream_options(move |options| {
        options.session_id = Some(session);
        options.cache_retention = Some(CacheRetention::Short);
    })
}

fn user(content: &str) -> Value {
    json!({"role": "user", "content": content, "timestamp": 1})
}

#[tokio::test]
async fn does_not_share_cache_across_sessions_or_requests_without_session_id() {
    let (faux, models) = registration(Default::default());
    faux.set_responses(vec![message("first"), message("second"), message("third")]);
    let model = faux.get_model(None).expect("model");
    let mut messages = vec![user("hello")];
    let ask = |messages: &Vec<Value>| context(json!({"messages": messages}));
    let first = complete_with(&models, model.clone(), ask(&messages), cached("session-1")).await;
    assert!(first.usage.cache_write > 0);
    messages.push(as_message(&first));
    messages.push(user("follow up"));
    let second = complete_with(&models, model.clone(), ask(&messages), cached("session-2")).await;
    assert_eq!(second.usage.cache_read, 0);
    assert!(second.usage.cache_write > 0);
    let third = complete_with(&models, model, ask(&messages), ApiStreamOptions::default()).await;
    assert_eq!((third.usage.cache_read, third.usage.cache_write), (0, 0));
}

#[tokio::test]
async fn simulates_prompt_caching_per_session_id() {
    let (faux, models) = registration(Default::default());
    faux.set_responses(vec![message("first"), message("second")]);
    let model = faux.get_model(None).expect("model");
    let mut messages = vec![user("hello")];
    let ask = |messages: &Vec<Value>| {
        context(json!({"systemPrompt": "Be concise.", "messages": messages}))
    };
    let first = complete_with(&models, model.clone(), ask(&messages), cached("session-1")).await;
    assert_eq!(first.usage.cache_read, 0);
    assert!(first.usage.cache_write > 0);
    messages.push(as_message(&first));
    messages.push(user("follow up"));
    let second = complete_with(&models, model, ask(&messages), cached("session-1")).await;
    assert!(second.usage.cache_read > 0);
}

#[tokio::test]
async fn counts_cached_characters_up_to_the_first_difference_in_the_joined_prompt() {
    let (faux, models) = registration(Default::default());
    faux.set_responses(vec![message("a"), message("b"), message("c")]);
    let model = faux.get_model(None).expect("model");
    let ask = |messages: Vec<Value>| context(json!({"messages": messages}));
    let usage = |response: &AssistantMessage| {
        (
            response.usage.input,
            response.usage.cache_read,
            response.usage.cache_write,
        )
    };
    let first = complete_with(
        &models,
        model.clone(),
        ask(vec![user("hello world")]),
        cached("session-1"),
    )
    .await;
    assert_eq!(usage(&first), (0, 0, 4));
    let extended = complete_with(
        &models,
        model.clone(),
        ask(vec![user("hello world"), user("next")]),
        cached("session-1"),
    )
    .await;
    assert_eq!(usage(&extended), (0, 4, 3));
    let edited = complete_with(
        &models,
        model,
        ask(vec![user("hello wide"), user("next")]),
        cached("session-1"),
    )
    .await;
    assert_eq!(usage(&edited), (0, 3, 4));
}

#[tokio::test]
async fn does_not_simulate_caching_when_cache_retention_is_none() {
    let (faux, models) = registration(Default::default());
    faux.set_responses(vec![message("first"), message("second")]);
    let model = faux.get_model(None).expect("model");
    let uncached = || {
        stream_options(|options| {
            options.session_id = Some("session-1".into());
            options.cache_retention = Some(CacheRetention::None);
        })
    };
    complete_with(
        &models,
        model.clone(),
        context(json!({"messages": [user("hello")]})),
        uncached(),
    )
    .await;
    let prior = as_message(&faux_assistant_message("first", Default::default()));
    let second = complete_with(
        &models,
        model,
        context(json!({"messages": [user("hello"), prior, user("follow up")]})),
        uncached(),
    )
    .await;
    assert_eq!((second.usage.cache_read, second.usage.cache_write), (0, 0));
}

#[tokio::test]
async fn streams_thinking_text_and_partial_tool_call_deltas() {
    let (faux, models) = registration(Default::default());
    faux.set_responses(vec![
        faux_assistant_message(
            vec![
                faux_thinking("thinking text"),
                faux_text("answer text"),
                faux_tool_call(
                    "echo",
                    json!({"text": "hi", "count": 12}),
                    Some("tool-1".into()),
                ),
            ],
            FauxAssistantMessageOptions {
                stop_reason: Some(StopReason::ToolUse),
                ..Default::default()
            },
        )
        .into(),
    ]);
    let events = events_of(&models, &faux, ApiStreamOptions::default()).await;
    let seen = kinds(&events);
    for kind in [
        "thinking_start",
        "thinking_delta",
        "text_start",
        "text_delta",
        "toolcall_start",
        "toolcall_delta",
        "toolcall_end",
    ] {
        assert!(seen.iter().any(|seen| seen == kind), "missing {kind}");
    }
    let deltas: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            AssistantMessageEvent::ToolCallDelta { delta, .. } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert!(deltas.len() > 1);
    let joined: Value = serde_json::from_str(&deltas.concat()).expect("tool arguments");
    assert_eq!(joined, json!({"text": "hi", "count": 12}));
}

#[tokio::test]
async fn streams_an_exact_event_order_for_fixed_size_chunks() {
    let (faux, models) = registration(RegisterFauxProviderOptions {
        token_size_min: Some(1),
        token_size_max: Some(1),
        ..Default::default()
    });
    faux.set_responses(vec![
        faux_assistant_message(
            vec![
                faux_thinking("go"),
                faux_text("ok"),
                faux_tool_call("echo", json!({}), Some("tool-1".into())),
            ],
            FauxAssistantMessageOptions {
                stop_reason: Some(StopReason::ToolUse),
                ..Default::default()
            },
        )
        .into(),
    ]);
    let events = events_of(&models, &faux, ApiStreamOptions::default()).await;
    match &events[0] {
        AssistantMessageEvent::Start { partial } => {
            assert_eq!(
                partial.read(|message| message.stop_reason),
                StopReason::Pending
            );
        }
        _ => panic!("expected start"),
    }
    assert_eq!(
        kinds(&events),
        [
            "start",
            "thinking_start",
            "thinking_delta",
            "thinking_end",
            "text_start",
            "text_delta",
            "text_end",
            "toolcall_start",
            "toolcall_delta",
            "toolcall_end",
            "done",
        ]
    );
}

#[tokio::test]
async fn streams_multiple_tool_calls_in_one_message() {
    let (faux, models) = registration(Default::default());
    faux.set_responses(vec![
        faux_assistant_message(
            vec![
                faux_tool_call("echo", json!({"text": "one"}), Some("tool-1".into())),
                faux_tool_call("echo", json!({"text": "two"}), Some("tool-2".into())),
            ],
            FauxAssistantMessageOptions {
                stop_reason: Some(StopReason::ToolUse),
                ..Default::default()
            },
        )
        .into(),
    ]);
    let seen = kinds(&events_of(&models, &faux, ApiStreamOptions::default()).await);
    assert_eq!(
        seen.iter().filter(|kind| *kind == "toolcall_start").count(),
        2
    );
    assert_eq!(
        seen.iter().filter(|kind| *kind == "toolcall_end").count(),
        2
    );
}

async fn terminal_error(stop_reason: StopReason, error_message: &str) {
    let (faux, models) = registration(RegisterFauxProviderOptions {
        token_size_min: Some(2),
        token_size_max: Some(2),
        ..Default::default()
    });
    let mut response = faux_assistant_message("partial", Default::default());
    response.stop_reason = stop_reason;
    response.error_message = Some(error_message.into());
    faux.set_responses(vec![response.into()]);
    let events = events_of(&models, &faux, ApiStreamOptions::default()).await;
    assert_eq!(
        kinds(&events),
        ["start", "text_start", "text_delta", "text_end", "error"]
    );
    match events.last() {
        Some(AssistantMessageEvent::Error { reason, error }) => {
            assert_eq!(*reason, stop_reason);
            error.read(|error| {
                assert_eq!(error.stop_reason, stop_reason);
                assert_eq!(error.error_message.as_deref(), Some(error_message));
            });
        }
        _ => panic!("expected a terminal error"),
    }
}

#[tokio::test]
async fn streams_an_explicit_assistant_error_message_as_a_terminal_error() {
    terminal_error(StopReason::Error, "upstream failed").await;
}

#[tokio::test]
async fn streams_an_explicit_assistant_aborted_message_as_a_terminal_error() {
    terminal_error(StopReason::Aborted, "Request was aborted").await;
}

fn paced() -> RegisterFauxProviderOptions {
    RegisterFauxProviderOptions {
        tokens_per_second: Some(100.0),
        token_size_min: Some(3),
        token_size_max: Some(3),
        ..Default::default()
    }
}

#[tokio::test]
async fn supports_aborting_before_the_first_chunk() {
    let (faux, models) = registration(RegisterFauxProviderOptions {
        tokens_per_second: Some(50.0),
        ..paced()
    });
    faux.set_responses(vec![message("abcdefghijklmnopqrstuvwxyz")]);
    let controller = CancellationToken::new();
    controller.cancel();
    let signal = controller.clone();
    let events = events_of(
        &models,
        &faux,
        stream_options(move |options| options.signal = Some(signal)),
    )
    .await;
    assert_eq!(events.len(), 1);
    match &events[0] {
        AssistantMessageEvent::Error { reason, error } => {
            assert_eq!(*reason, StopReason::Aborted);
            assert_eq!(error.read(|error| error.stop_reason), StopReason::Aborted);
        }
        _ => panic!("expected an aborted error"),
    }
}

async fn abort_mid_stream(response: AssistantMessage, delta: &str, start: &str, end: &str) {
    let (faux, models) = registration(paced());
    faux.set_responses(vec![response.into()]);
    let controller = CancellationToken::new();
    let signal = controller.clone();
    let mut stream = models.stream(
        faux.get_model(None).expect("model"),
        hello(),
        stream_options(move |options| options.signal = Some(signal)),
        ModelsRequestTransforms::default(),
    );
    let mut seen = Vec::new();
    let mut deltas = 0;
    while let Some(event) = stream.next().await {
        let kind = kinds(std::slice::from_ref(&event)).remove(0);
        if kind == delta {
            deltas += 1;
            controller.cancel();
        }
        seen.push(kind);
    }
    assert_eq!(deltas, 1);
    assert!(seen.iter().any(|kind| kind == start));
    assert!(seen.iter().any(|kind| kind == delta));
    assert!(seen.iter().any(|kind| kind == "error"));
    assert!(!seen.iter().any(|kind| kind == end));
}

#[tokio::test]
async fn supports_aborting_mid_text_stream_when_paced() {
    abort_mid_stream(
        faux_assistant_message("abcdefghijklmnopqrstuvwxyz", Default::default()),
        "text_delta",
        "text_start",
        "text_end",
    )
    .await;
}

#[tokio::test]
async fn supports_aborting_mid_thinking_stream_when_paced() {
    let mut response = faux_assistant_message("ignored", Default::default());
    response.content = vec![faux_thinking("abcdefghijklmnopqrstuvwxyz")];
    abort_mid_stream(response, "thinking_delta", "thinking_start", "thinking_end").await;
}

#[tokio::test]
async fn supports_aborting_mid_toolcall_stream_when_paced() {
    let mut response = faux_assistant_message("done", Default::default());
    response.content = vec![faux_tool_call(
        "echo",
        json!({"text": "abcdefghijklmnopqrstuvwxyz", "count": 123456789}),
        Some("tool-1".into()),
    )];
    response.stop_reason = StopReason::ToolUse;
    abort_mid_stream(response, "toolcall_delta", "toolcall_start", "toolcall_end").await;
}
