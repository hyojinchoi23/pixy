use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use pixy_ai::{
    api::azure_openai_responses::{self, AzureOpenAIResponsesOptions},
    models::ApiStreamOptions,
    providers::{all::get_builtin_model, azure::azure_provider},
    types::{
        CacheRetention, Context, Model, SimpleStreamOptions, StreamError, StreamHooks,
        StreamOptions, ThinkingLevel, Tool, TranscriptContext,
    },
    utils::{http::Fetch, transcript::normalize_context},
};
use serde_json::{Value, json};

use crate::provider_support::{
    Capture, Reply, Script, assistant, collect, data_events, message, model, wire,
};

fn azure(id: &str) -> Model {
    (*get_builtin_model("azure", id).unwrap_or_else(|| panic!("missing azure/{id}"))).clone()
}

fn hello_context() -> TranscriptContext {
    normalize_context(Context {
        messages: vec![message(json!({"role":"user","content":"hello"}))],
        system_prompt: None,
        tools: vec![],
    })
}

fn responses_reply() -> Reply {
    Reply::sse(data_events([
        json!({"type":"response.created","sequence_number":0,"response":{"id":"resp_azure"}}),
        json!({"type":"response.completed","sequence_number":1,"response":{"id":"resp_azure","status":"completed"}}),
    ]))
}

fn responses_script() -> Arc<Script> {
    Script::constant(responses_reply)
}

fn completions_reply() -> Reply {
    let body = data_events([json!({
        "choices": [{"delta": {}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "prompt_tokens_details": {"cached_tokens": 0}},
    })]) + "data: [DONE]\n\n";
    Reply::sse(body)
}

async fn run(
    model: &Model,
    context: TranscriptContext,
    fetch: Arc<dyn Fetch>,
    edit: impl FnOnce(&mut AzureOpenAIResponsesOptions),
) -> Value {
    let mut options = AzureOpenAIResponsesOptions::default();
    options.stream.api_key = Some("test-api-key".into());
    options.stream.fetch = Some(fetch);
    edit(&mut options);
    let (_, result) = collect(azure_openai_responses::stream(
        Arc::new(model.clone()),
        context,
        options,
    ))
    .await;
    wire(&result)
}

async fn request_url(base: &str) -> String {
    let script = responses_script();
    let base = base.to_owned();
    run(
        &azure("gpt-4o-mini"),
        hello_context(),
        script.clone(),
        move |options| {
            options
                .stream
                .env
                .insert("AZURE_OPENAI_BASE_URL".into(), base);
        },
    )
    .await;
    script.requests()[0].url.clone()
}

#[tokio::test]
async fn normalizes_azure_endpoints_to_openai_v1() {
    let cases = [
        (
            "https://marc-quicktests-resource.cognitiveservices.azure.com",
            "https://marc-quicktests-resource.cognitiveservices.azure.com/openai/v1",
        ),
        (
            "https://marc-quicktests-resource.ai.azure.com",
            "https://marc-quicktests-resource.ai.azure.com/openai/v1",
        ),
        (
            "https://my-resource.openai.azure.com",
            "https://my-resource.openai.azure.com/openai/v1",
        ),
        (
            "https://my-resource.cognitiveservices.azure.com/openai",
            "https://my-resource.cognitiveservices.azure.com/openai/v1",
        ),
        (
            "https://my-resource.cognitiveservices.azure.com/openai/v1",
            "https://my-resource.cognitiveservices.azure.com/openai/v1",
        ),
        (
            "https://my-resource.services.ai.azure.com/openai/v1/responses",
            "https://my-resource.services.ai.azure.com/openai/v1",
        ),
        (
            "https://my-resource.openai.azure.com/openai?api-version=2024-12-01",
            "https://my-resource.openai.azure.com/openai/v1",
        ),
    ];
    for (input, base) in cases {
        assert_eq!(
            request_url(input).await,
            format!("{base}/responses?api-version=v1"),
            "{input}"
        );
    }
}

#[tokio::test]
async fn preserves_non_azure_proxy_paths_and_their_query_params() {
    assert_eq!(
        request_url("https://my-proxy.example.com/v1").await,
        "https://my-proxy.example.com/v1/responses?api-version=v1"
    );
    assert_eq!(
        request_url("https://my-proxy.example.com/v1?custom=true").await,
        "https://my-proxy.example.com/v1/responses?custom=true&api-version=v1"
    );
}

#[tokio::test]
async fn throws_on_invalid_urls() {
    let result = run(
        &azure("gpt-4o-mini"),
        hello_context(),
        responses_script(),
        |options| {
            options
                .stream
                .env
                .insert("AZURE_OPENAI_BASE_URL".into(), "not-a-url".into());
        },
    )
    .await;
    assert_eq!(result["stopReason"], "error");
    assert!(
        result["errorMessage"]
            .as_str()
            .is_some_and(|message| message.contains("Invalid Azure OpenAI base URL"))
    );
}

async fn body_with(edit: impl FnOnce(&mut AzureOpenAIResponsesOptions)) -> Value {
    let script = responses_script();
    run(
        &azure("gpt-4o-mini"),
        hello_context(),
        script.clone(),
        |options| {
            options.azure.azure_base_url = Some("https://my-resource.openai.azure.com".into());
            edit(options);
        },
    )
    .await;
    script.requests()[0].body.clone()
}

#[tokio::test]
async fn clamps_prompt_cache_key_to_the_64_character_limit() {
    let body = body_with(|options| options.stream.session_id = Some("x".repeat(67))).await;
    assert_eq!(body["prompt_cache_key"], "x".repeat(64));
}

#[tokio::test]
async fn disables_server_side_response_storage() {
    assert_eq!(body_with(|_| {}).await["store"], false);
}

#[tokio::test]
async fn honors_supports_strict_mode_false() {
    let mut azure_model = azure("gpt-4o-mini");
    azure_model.compat = serde_json::from_value(json!({"supportsStrictMode": false})).ok();
    let tool: Tool = serde_json::from_value(json!({
        "name": "preferred",
        "description": "Preferred constrained tool",
        "parameters": {"type": "object", "properties": {"value": {"type": "string"}}, "required": ["value"]},
        "constrainedSampling": {"type": "json_schema", "strict": "prefer"},
    }))
    .expect("tool");
    let context = normalize_context(Context {
        messages: vec![message(json!({"role":"user","content":"hello"}))],
        system_prompt: None,
        tools: vec![Arc::new(tool)],
    });
    let script = responses_script();
    run(&azure_model, context, script.clone(), |options| {
        options.azure.azure_base_url = Some("https://my-resource.openai.azure.com".into());
    })
    .await;
    assert!(
        script.requests()[0].body["tools"][0]
            .get("strict")
            .is_none()
    );
}

#[tokio::test]
async fn builds_the_default_url_from_azure_openai_resource_name() {
    let script = responses_script();
    run(
        &azure("gpt-4o-mini"),
        hello_context(),
        script.clone(),
        |options| {
            options
                .stream
                .env
                .insert("AZURE_OPENAI_RESOURCE_NAME".into(), "my-resource".into());
        },
    )
    .await;
    assert_eq!(
        script.requests()[0].url,
        "https://my-resource.openai.azure.com/openai/v1/responses?api-version=v1"
    );
}

#[tokio::test]
async fn forwards_parsed_events_in_order_before_normalizing_the_response() {
    let capture = Arc::new(Capture::default());
    let hooks = capture.clone();
    let result = run(
        &azure("gpt-4o-mini"),
        hello_context(),
        responses_script(),
        move |options| {
            options.azure.azure_base_url = Some("https://my-resource.openai.azure.com".into());
            options.stream.hooks = Some(hooks);
        },
    )
    .await;
    assert_eq!(
        *capture.events.lock().expect("events"),
        vec![
            json!({"type":"response.created","sequence_number":0,"response":{"id":"resp_azure"}}),
            json!({"type":"response.completed","sequence_number":1,"response":{"id":"resp_azure","status":"completed"}}),
        ]
    );
    assert_eq!(result["stopReason"], "stop");
    assert_eq!(result["responseId"], "resp_azure");
}

#[tokio::test]
async fn uses_pis_user_agent_by_default_and_lets_explicit_headers_override_it() {
    let script = responses_script();
    run(
        &azure("gpt-4o-mini"),
        hello_context(),
        script.clone(),
        |options| {
            options.azure.azure_base_url = Some("https://my-resource.openai.azure.com".into());
        },
    )
    .await;
    assert!(
        script.requests()[0].headers["user-agent"]
            .starts_with(pixy_identity::PROVIDER_USER_AGENT_VERSION_PREFIX)
    );
    let script = responses_script();
    run(
        &azure("gpt-4o-mini"),
        hello_context(),
        script.clone(),
        |options| {
            options.azure.azure_base_url = Some("https://my-resource.openai.azure.com".into());
            options
                .stream
                .headers
                .insert("User-Agent".into(), Some("custom-agent".into()));
        },
    )
    .await;
    assert_eq!(script.requests()[0].headers["user-agent"], "custom-agent");
    assert_eq!(script.requests()[0].headers["api-key"], "test-api-key");
}

#[test]
fn keeps_openais_long_context_price_tier_on_azure_openai_models() {
    let model = azure("gpt-6-sol");
    let openai = get_builtin_model("openai", "gpt-6-sol").expect("openai gpt-6-sol");
    assert_eq!(model.provider, "azure");
    assert_eq!(model.api, "azure-openai-responses");
    assert_eq!(model.context_window, 1_050_000);
    assert_eq!(
        serde_json::to_value(&model.cost).expect("cost"),
        serde_json::to_value(&openai.cost).expect("cost")
    );
}

struct FailPayload {
    seen: Mutex<Vec<Value>>,
}

impl StreamHooks for FailPayload {
    fn on_payload<'a>(
        &'a self,
        payload: &'a mut Value,
        _: &'a Model,
    ) -> BoxFuture<'a, Result<(), StreamError>> {
        Box::pin(async move {
            self.seen.lock().expect("seen").push(payload.clone());
            Err(StreamError::new("payload captured"))
        })
    }
}

fn tool_context() -> TranscriptContext {
    let tool: Tool = serde_json::from_value(json!({
        "name": "read",
        "description": "Read a file",
        "parameters": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]},
    }))
    .expect("tool");
    normalize_context(Context {
        messages: vec![message(json!({"role":"user","content":"Summarize this"}))],
        system_prompt: None,
        tools: vec![Arc::new(tool)],
    })
}

fn tool_choice_model() -> Model {
    model(json!({
        "id": "test-deployment", "name": "Test Deployment", "api": "azure-openai-responses",
        "provider": "azure", "baseUrl": "http://127.0.0.1:9/openai/v1",
        "reasoning": false, "contextWindow": 10000, "maxTokens": 1000,
    }))
}

#[tokio::test]
async fn forwards_provider_specific_tool_choice_while_preserving_tool_definitions() {
    let hooks = Arc::new(FailPayload {
        seen: Mutex::default(),
    });
    let mut options = AzureOpenAIResponsesOptions {
        tool_choice: Some(json!("required")),
        ..Default::default()
    };
    options.stream.api_key = Some("test-key".into());
    options.stream.hooks = Some(hooks.clone());
    collect(azure_openai_responses::stream(
        Arc::new(tool_choice_model()),
        tool_context(),
        options,
    ))
    .await;
    let payload = hooks.seen.lock().expect("seen")[0].clone();
    assert_eq!(payload["tool_choice"], "required");
    assert_eq!(payload["tools"].as_array().map(Vec::len), Some(1));
}

#[tokio::test]
async fn forwards_provider_neutral_tool_choice_from_simple_options() {
    let hooks = Arc::new(FailPayload {
        seen: Mutex::default(),
    });
    let mut options = SimpleStreamOptions {
        tool_choice: Some(json!("none")),
        ..Default::default()
    };
    options.stream.api_key = Some("test-key".into());
    options.stream.hooks = Some(hooks.clone());
    let stream = azure_openai_responses::stream_simple(
        Arc::new(tool_choice_model()),
        tool_context(),
        options,
    )
    .expect("stream");
    collect(stream).await;
    let payload = hooks.seen.lock().expect("seen")[0].clone();
    assert_eq!(payload["tool_choice"], "none");
    assert_eq!(payload["tools"].as_array().map(Vec::len), Some(1));
}

fn reasoning_model() -> Model {
    model(json!({
        "id": "gpt-5-mini", "name": "GPT-5 Mini", "api": "azure-openai-responses",
        "provider": "azure", "baseUrl": "https://example.invalid",
        "reasoning": true, "contextWindow": 400000, "maxTokens": 128000,
    }))
}

#[tokio::test]
async fn preserves_or_rewrites_responses_tool_item_ids_by_transcript_origin() {
    let target = reasoning_model();
    let mut alternate_api = target.clone();
    alternate_api.api = "openai-responses".into();
    for (model, provider, api, source_model, call_id, item_id) in [
        (
            &target,
            "azure",
            "azure-openai-responses",
            target.id.as_str(),
            "call_legacy",
            Some("fc_legacy"),
        ),
        (
            &target,
            "azure",
            "azure-openai-responses",
            "other-model",
            "call_legacy",
            None,
        ),
        (
            &target,
            "azure",
            "openai-responses",
            target.id.as_str(),
            "call_legacy",
            Some("fc_1teqie5kagk6t"),
        ),
        (
            &target,
            "openai",
            "azure-openai-responses",
            target.id.as_str(),
            "call_legacy",
            Some("fc_1teqie5kagk6t"),
        ),
        (
            &alternate_api,
            "openai",
            "openai-responses",
            target.id.as_str(),
            "call_legacy_fc_legacy",
            None,
        ),
    ] {
        let context = normalize_context(Context {
            messages: vec![
                assistant(
                    api,
                    provider,
                    source_model,
                    json!([{"type": "toolCall", "id": "call_legacy|fc_legacy",
                        "name": "lookup", "arguments": {}}]),
                ),
                message(
                    json!({"role": "toolResult", "toolCallId": "call_legacy|fc_legacy",
                    "toolName": "lookup", "content": [{"type": "text", "text": "found"}],
                    "isError": false}),
                ),
            ],
            system_prompt: None,
            tools: vec![],
        });
        let script = responses_script();
        run(model, context, script.clone(), |options| {
            options.azure.azure_base_url = Some("https://example.invalid".into());
        })
        .await;
        let input = &script.requests()[0].body["input"];
        assert_eq!(input[0]["type"], "function_call");
        assert_eq!(input[0]["call_id"], call_id);
        assert_eq!(input[0]["id"].as_str(), item_id);
        assert_eq!(
            input[1],
            json!({
                "type": "function_call_output", "call_id": call_id, "output": "found",
            })
        );
    }
}

async fn replayed_reasoning(done_encrypted: Option<&str>) -> Value {
    let mut done = json!({"type": "reasoning", "id": "rs_test", "summary": []});
    if let Some(encrypted) = done_encrypted {
        done["encrypted_content"] = json!(encrypted);
    }
    let mut completed = done.clone();
    completed["encrypted_content"] = json!("from-response-completed");
    let body = data_events([
        json!({"type":"response.output_item.added","output_index":0,"sequence_number":0,"item":{"type":"reasoning","id":"rs_test","summary":[]}}),
        json!({"type":"response.output_item.done","output_index":0,"sequence_number":1,"item":done}),
        json!({"type":"response.completed","sequence_number":2,"response":{"id":"resp_test","status":"completed","output":[completed]}}),
    ]);
    let script = Script::constant(move || Reply::sse(body.clone()));
    let first = run(&reasoning_model(), hello_context(), script, |options| {
        options.azure.azure_base_url = Some("https://example.invalid".into());
    })
    .await;
    assert_eq!(first["stopReason"], "stop", "{first}");
    let replay = normalize_context(Context {
        messages: vec![
            message(json!({"role":"user","content":"first"})),
            message(first),
            message(json!({"role":"user","content":"follow-up"})),
        ],
        system_prompt: None,
        tools: vec![],
    });
    let capture = Capture::failing();
    let mut options = AzureOpenAIResponsesOptions::default();
    options.stream.api_key = Some("test-key".into());
    options.azure.azure_base_url = Some("https://example.invalid".into());
    options.stream.hooks = Some(capture.clone());
    collect(azure_openai_responses::stream(
        Arc::new(reasoning_model()),
        replay,
        options,
    ))
    .await;
    capture.payload()["input"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["type"] == "reasoning"))
        .cloned()
        .expect("reasoning item")
}

#[tokio::test]
async fn preserves_existing_encrypted_content_from_output_item_done() {
    let item = replayed_reasoning(Some("from-output-item-done")).await;
    assert_eq!(item["id"], "rs_test");
    assert_eq!(item["encrypted_content"], "from-output-item-done");
}

#[tokio::test]
async fn fills_encrypted_content_when_output_item_done_omitted_it() {
    let item = replayed_reasoning(None).await;
    assert_eq!(item["id"], "rs_test");
    assert_eq!(item["encrypted_content"], "from-response-completed");
}

fn deepseek() -> Model {
    azure("deepseek-v4-pro")
}

fn env_with(pairs: &[(&str, &str)]) -> StreamOptions {
    let mut options = StreamOptions {
        api_key: Some("test-key".into()),
        ..Default::default()
    };
    options.env.insert(
        "AZURE_OPENAI_BASE_URL".into(),
        "https://my-resource.services.ai.azure.com".into(),
    );
    for (name, value) in pairs {
        options.env.insert((*name).into(), (*value).into());
    }
    options
}

fn completions_context() -> TranscriptContext {
    normalize_context(Context {
        messages: vec![message(json!({"role":"user","content":"hi"}))],
        system_prompt: Some("sys".into()),
        tools: vec![],
    })
}

async fn provider_stream(
    model: &Model,
    context: TranscriptContext,
    mut stream: StreamOptions,
    api: Value,
) -> (Arc<Script>, Value) {
    let script = Script::constant(completions_reply);
    stream.fetch = Some(script.clone());
    let result = azure_provider()
        .stream(
            Arc::new(model.clone()),
            context,
            ApiStreamOptions {
                stream,
                api: api.as_object().cloned().unwrap_or_default(),
            },
        )
        .expect("stream");
    let (_, result) = collect(result).await;
    (script, wire(&result))
}

async fn provider_simple(
    model: &Model,
    context: TranscriptContext,
    stream: StreamOptions,
    reasoning: Option<ThinkingLevel>,
) -> (Arc<Script>, Value) {
    let script = Script::constant(completions_reply);
    let mut options = SimpleStreamOptions {
        stream,
        reasoning,
        ..Default::default()
    };
    options.stream.fetch = Some(script.clone());
    let result = azure_provider()
        .stream_simple(Arc::new(model.clone()), context, options)
        .expect("stream");
    let (_, result) = collect(result).await;
    (script, wire(&result))
}

fn body(script: &Script) -> Value {
    script.requests()[0].body.clone()
}

#[tokio::test]
async fn turns_thinking_on_with_reasoning_effort_instead_of_deepseeks_thinking_field() {
    let (script, _) = provider_simple(
        &deepseek(),
        completions_context(),
        env_with(&[]),
        Some(ThinkingLevel::High),
    )
    .await;
    assert_eq!(body(&script)["reasoning_effort"], "high");
    assert!(body(&script).get("thinking").is_none());
}

#[tokio::test]
async fn clamps_thinking_levels_the_deployment_does_not_accept() {
    let (script, _) = provider_simple(
        &deepseek(),
        completions_context(),
        env_with(&[]),
        Some(ThinkingLevel::Max),
    )
    .await;
    assert_eq!(body(&script)["reasoning_effort"], "high");
}

#[tokio::test]
async fn sends_no_reasoning_effort_when_no_thinking_level_is_requested() {
    let (script, _) =
        provider_simple(&deepseek(), completions_context(), env_with(&[]), None).await;
    assert!(body(&script).get("reasoning_effort").is_none());
    assert!(body(&script).get("thinking").is_none());
}

#[tokio::test]
async fn omits_prompt_cache_parameters_when_long_retention_comes_from_pixy_cache_retention() {
    let mut stream = env_with(&[(pixy_identity::ENV_CACHE_RETENTION, "long")]);
    stream.session_id = Some("session-env".into());
    let (script, _) = provider_stream(&deepseek(), completions_context(), stream, json!({})).await;
    assert!(body(&script).get("prompt_cache_key").is_none());
    assert!(body(&script).get("prompt_cache_retention").is_none());
}

#[tokio::test]
async fn sends_the_system_prompt_under_the_system_role() {
    let (script, _) = provider_stream(
        &deepseek(),
        completions_context(),
        env_with(&[]),
        json!({"reasoningEffort": "low"}),
    )
    .await;
    assert_eq!(body(&script)["messages"][0]["role"], "system");
    assert_eq!(body(&script)["messages"][0]["content"], "sys");
}

#[tokio::test]
async fn keeps_mid_conversation_system_messages_in_place() {
    let context = normalize_context(Context {
        messages: vec![
            message(json!({"role":"user","content":"hi"})),
            message(json!({"role":"system","content":"second"})),
            message(json!({"role":"user","content":"again"})),
        ],
        system_prompt: Some("first".into()),
        tools: vec![],
    });
    let (script, _) = provider_stream(&deepseek(), context, env_with(&[]), json!({})).await;
    let sent = body(&script);
    let roles: Vec<&str> = sent["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .map(|message| message["role"].as_str().expect("role"))
        .collect();
    assert_eq!(roles, ["system", "user", "system", "user"]);
}

#[tokio::test]
async fn omits_prompt_cache_parameters_even_when_long_retention_is_requested() {
    let mut stream = env_with(&[]);
    stream.cache_retention = Some(CacheRetention::Long);
    stream.session_id = Some("session-1".into());
    let (script, _) = provider_stream(&deepseek(), completions_context(), stream, json!({})).await;
    assert!(body(&script).get("prompt_cache_key").is_none());
    assert!(body(&script).get("prompt_cache_retention").is_none());
}

#[tokio::test]
async fn replays_reasoning_content_on_assistant_turns() {
    let turn = assistant(
        "openai-completions",
        "azure",
        "deepseek-v4-pro",
        json!([
            {"type":"thinking","thinking":"internal reasoning","thinkingSignature":"reasoning_content"},
            {"type":"text","text":"answer"},
        ]),
    );
    let mut turn = turn;
    if let pixy_ai::types::Message::Assistant(inner) = &mut turn {
        Arc::make_mut(inner).stop_reason = pixy_ai::types::StopReason::Stop;
    }
    let context = normalize_context(Context {
        messages: vec![
            message(json!({"role":"user","content":"first"})),
            turn,
            message(json!({"role":"user","content":"second"})),
        ],
        system_prompt: Some("sys".into()),
        tools: vec![],
    });
    let (script, _) = provider_stream(&deepseek(), context, env_with(&[]), json!({})).await;
    let assistant = body(&script)["messages"]
        .as_array()
        .and_then(|messages| {
            messages
                .iter()
                .find(|message| message["role"] == "assistant")
        })
        .cloned()
        .expect("assistant");
    assert_eq!(assistant["reasoning_content"], "internal reasoning");
}

#[tokio::test]
async fn normalizes_the_azure_endpoint_the_completions_client_is_built_with() {
    let (script, _) =
        provider_stream(&deepseek(), completions_context(), env_with(&[]), json!({})).await;
    assert_eq!(
        script.requests()[0].url,
        "https://my-resource.services.ai.azure.com/openai/v1/chat/completions"
    );
}

#[tokio::test]
async fn surfaces_an_unconfigured_endpoint_as_an_error_event_rather_than_throwing_out_of_stream() {
    let mut stream = env_with(&[]);
    stream.env.shift_remove("AZURE_OPENAI_BASE_URL");
    let (script, result) =
        provider_stream(&deepseek(), completions_context(), stream, json!({})).await;
    assert_eq!(result["stopReason"], "error");
    assert!(
        result["errorMessage"]
            .as_str()
            .is_some_and(|message| message.contains("Azure OpenAI base URL is required"))
    );
    assert!(script.requests().is_empty());
}

#[tokio::test]
async fn sends_the_model_id_as_the_request_model() {
    let (script, result) =
        provider_stream(&deepseek(), completions_context(), env_with(&[]), json!({})).await;
    assert_eq!(body(&script)["model"], "deepseek-v4-pro");
    assert_eq!(result["model"], "deepseek-v4-pro");
}

#[tokio::test]
async fn sends_the_mapped_deployment_name_while_keeping_the_catalog_id_on_the_message() {
    let stream = env_with(&[(
        "AZURE_OPENAI_DEPLOYMENT_NAME_MAP",
        "deepseek-v4-pro=my-deepseek",
    )]);
    let (script, result) = provider_simple(&deepseek(), completions_context(), stream, None).await;
    assert_eq!(body(&script)["model"], "my-deepseek");
    assert_eq!(result["model"], "deepseek-v4-pro");
}

struct Temperature {
    seen_model: Mutex<Option<Value>>,
}

impl StreamHooks for Temperature {
    fn on_payload<'a>(
        &'a self,
        payload: &'a mut Value,
        _: &'a Model,
    ) -> BoxFuture<'a, Result<(), StreamError>> {
        Box::pin(async move {
            *self.seen_model.lock().expect("seen") = Some(payload["model"].clone());
            payload["temperature"] = json!(0.1);
            Ok(())
        })
    }
}

#[tokio::test]
async fn passes_the_deployment_name_through_a_callers_on_payload() {
    let mut stream = env_with(&[(
        "AZURE_OPENAI_DEPLOYMENT_NAME_MAP",
        "deepseek-v4-pro=my-deepseek",
    )]);
    let hooks = Arc::new(Temperature {
        seen_model: Mutex::new(None),
    });
    stream.hooks = Some(hooks.clone());
    let (script, _) = provider_stream(&deepseek(), completions_context(), stream, json!({})).await;
    assert_eq!(
        *hooks.seen_model.lock().expect("seen"),
        Some(json!("my-deepseek"))
    );
    assert_eq!(body(&script)["model"], "my-deepseek");
    assert_eq!(body(&script)["temperature"], 0.1);
}

#[tokio::test]
async fn still_routes_responses_models_to_the_responses_api() {
    let script = responses_script();
    let mut stream = env_with(&[]);
    stream.fetch = Some(script.clone());
    let result = azure_provider()
        .stream(
            Arc::new(azure("gpt-4o-mini")),
            completions_context(),
            ApiStreamOptions {
                stream,
                api: Default::default(),
            },
        )
        .expect("stream");
    collect(result).await;
    assert!(script.requests()[0].url.contains("/responses?"));
}

#[tokio::test]
async fn routes_openai_completions_models_to_chat_completions() {
    let (script, _) =
        provider_stream(&deepseek(), completions_context(), env_with(&[]), json!({})).await;
    assert!(script.requests()[0].url.contains("/chat/completions"));
}

fn sampling_model(sampling: Value, extra: Value) -> Model {
    let mut props = json!({
        "id": "test-model", "name": "Test Model", "api": "azure-openai-responses",
        "provider": "test", "baseUrl": "https://example.invalid",
        "contextWindow": 1000, "maxTokens": 100,
    });
    if !sampling.is_null() {
        props["samplingParams"] = sampling;
    }
    for (key, value) in extra.as_object().into_iter().flatten() {
        props[key] = value.clone();
    }
    model(props)
}

async fn sampled_body(model: Model, edit: impl FnOnce(&mut AzureOpenAIResponsesOptions)) -> Value {
    let hooks = Arc::new(FailPayload {
        seen: Mutex::default(),
    });
    let mut options = AzureOpenAIResponsesOptions::default();
    options.stream.api_key = Some("test-key".into());
    options.stream.hooks = Some(hooks.clone());
    edit(&mut options);
    collect(azure_openai_responses::stream(
        Arc::new(model),
        hello_context(),
        options,
    ))
    .await;
    hooks.seen.lock().expect("seen")[0].clone()
}

fn sampling_params(value: Value) -> pixy_ai::types::JsonObject {
    value.as_object().cloned().expect("object")
}

#[tokio::test]
async fn applies_model_level_sampling_params_with_request_keys_taking_precedence() {
    let payload = sampled_body(
        sampling_model(json!({"top_p": 0.95, "min_p": 0.05}), json!({})),
        |options| options.stream.sampling_params = sampling_params(json!({"top_p": 0.5})),
    )
    .await;
    assert_eq!(payload["top_p"], 0.5);
    assert_eq!(payload["min_p"], 0.05);
}

#[tokio::test]
async fn applies_thinking_level_params_between_model_and_request_params() {
    let model = sampling_model(
        json!({"temperature": 1, "top_p": 0.95}),
        json!({"reasoning": true, "samplingParamsByThinkingLevel": {"low": {"temperature": 0.6, "top_k": 64}}}),
    );
    let payload = sampled_body(model, |options| {
        options.reasoning_effort = Some(ThinkingLevel::Low);
        options.stream.sampling_params = sampling_params(json!({"top_p": 0.5}));
    })
    .await;
    assert_eq!(payload["temperature"], 0.6);
    assert_eq!(payload["top_p"], 0.5);
    assert_eq!(payload["top_k"], 64);
}

#[tokio::test]
async fn uses_medium_sampling_params_for_summary_only_requests() {
    let model = sampling_model(
        Value::Null,
        json!({"reasoning": true, "samplingParamsByThinkingLevel": {"off": {"temperature": 0.7}, "medium": {"temperature": 0.8}}}),
    );
    let payload = sampled_body(model, |options| {
        options.reasoning_summary = Some("auto".into())
    })
    .await;
    assert_eq!(payload["reasoning"]["effort"], "medium");
    assert_eq!(payload["temperature"], 0.8);
}

#[tokio::test]
async fn reports_each_failed_attempt_to_on_response() {
    let script = Script::constant(|| {
        Reply::with_status(
            429,
            json!({"error": {"message": "rate limited", "type": "rate_limit_error", "code": 429}})
                .to_string(),
        )
        .header("content-type", "application/json")
        .header("retry-after", "0")
        .header("x-request-id", "req-1")
    });
    let capture = Arc::new(Capture::default());
    let hooks = capture.clone();
    let model = sampling_model(Value::Null, json!({"baseUrl": "http://127.0.0.1:9"}));
    let result = run(&model, hello_context(), script.clone(), move |options| {
        options.stream.max_retries = 1;
        options.stream.hooks = Some(hooks);
    })
    .await;
    assert_eq!(result["stopReason"], "error");
    assert_eq!(script.requests().len(), 2);
    let responses = capture.responses.lock().expect("responses");
    assert_eq!(
        responses
            .iter()
            .map(|response| response.status)
            .collect::<Vec<_>>(),
        [429, 429]
    );
    assert_eq!(responses[0].headers["retry-after"], "0");
    assert_eq!(responses[0].headers["x-request-id"], "req-1");
}
