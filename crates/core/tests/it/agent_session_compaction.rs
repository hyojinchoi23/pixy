use std::sync::Arc;

use futures::future::BoxFuture;
use parking_lot::Mutex;
use pixy_ai::{
    auth::types::{
        ApiKeyAuth, ApiKeyCredential, AuthContext, AuthFuture, AuthResult, ModelAuth, ProviderAuth,
    },
    providers::faux::{
        FauxAssistantMessageOptions, FauxModelDefinition, FauxResponseStep, faux_assistant_message,
        faux_tool_call,
    },
    types::{AssistantMessage, StopReason, Usage},
};
use pixy_core::core::{
    agent_session::{AgentSessionEvent, CompactionEventReason, PromptOptions},
    compaction::{CompactionResult, estimate_tokens},
    extensions::{
        CompactionResult as ExtensionCompaction, SessionBeforeCompactEvent,
        SessionBeforeCompactResult, SessionCompactFailedEvent,
    },
    messages::AgentMessage as CoreMessage,
    model_config::ConfiguredModel,
    provider_composer::ModelProvider,
    settings_manager::Settings,
};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::session_support::{
    Factory, Harness, HarnessOptions, create_harness, factory, message_text, role_of, text_result,
    text_tool,
};
use crate::summary_support::{Requests, scripted_stream_fn, summary_response};

pub fn settings(value: Value) -> Settings {
    value.as_object().cloned().unwrap()
}

pub fn reply(text: &str) -> FauxResponseStep {
    faux_assistant_message(text, FauxAssistantMessageOptions::default()).into()
}

pub fn reply_with(text: &str, stop_reason: StopReason) -> FauxResponseStep {
    faux_assistant_message(
        text,
        FauxAssistantMessageOptions {
            stop_reason: Some(stop_reason),
            ..Default::default()
        },
    )
    .into()
}

pub fn error_reply(message: &str) -> FauxResponseStep {
    faux_assistant_message(
        "",
        FauxAssistantMessageOptions {
            stop_reason: Some(StopReason::Error),
            error_message: Some(message.to_owned()),
            ..Default::default()
        },
    )
    .into()
}

pub fn tool_reply(name: &str) -> FauxResponseStep {
    faux_assistant_message(
        vec![faux_tool_call(name, json!({}), None)],
        FauxAssistantMessageOptions {
            stop_reason: Some(StopReason::ToolUse),
            ..Default::default()
        },
    )
    .into()
}

pub fn compaction_summary(summary: &'static str) -> Factory {
    factory(move |api| {
        api.on_sync::<SessionBeforeCompactEvent>(move |event, _ctx| {
            Ok(Some(SessionBeforeCompactResult {
                cancel: None,
                compaction: Some(ExtensionCompaction {
                    summary: summary.to_owned(),
                    first_kept_entry_id: event.preparation["firstKeptEntryId"]
                        .as_str()
                        .map(str::to_owned),
                    tokens_before: event.preparation["tokensBefore"].as_u64().unwrap_or(0),
                    details: Some(json!({})),
                    usage: None,
                }),
            }))
        })?;
        Ok(())
    })
}

pub fn usage_of(total_tokens: i64) -> Usage {
    serde_json::from_value(json!({
        "input": total_tokens, "output": 0, "cacheRead": 0, "cacheWrite": 0,
        "totalTokens": total_tokens,
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0},
    }))
    .unwrap()
}

pub struct AssistantOptions {
    pub stop_reason: StopReason,
    pub error_message: Option<&'static str>,
    pub total_tokens: i64,
    pub timestamp: i64,
}

pub fn now() -> i64 {
    chrono_now()
}

fn chrono_now() -> i64 {
    pixy_ai::utils::event_stream::now_ms()
}

pub fn assistant_for(harness: &Harness, options: AssistantOptions) -> AssistantMessage {
    let model = harness.model();
    let mut message = faux_assistant_message(
        "",
        FauxAssistantMessageOptions {
            stop_reason: Some(options.stop_reason),
            error_message: options.error_message.map(str::to_owned),
            timestamp: Some(options.timestamp),
            ..Default::default()
        },
    );
    message.api = model.api.clone();
    message.provider = model.provider.clone();
    message.model = model.id.clone();
    message.usage = usage_of(options.total_tokens);
    message
}

pub fn append_user(harness: &Harness, text: &str, timestamp: i64) -> String {
    harness
        .session_manager
        .lock()
        .append_message(CoreMessage::new(json!({
            "role": "user",
            "content": [{"type": "text", "text": text}],
            "timestamp": timestamp,
        })))
        .unwrap()
}

pub fn assistant_json(message: &AssistantMessage) -> Value {
    serde_json::to_value(pixy_ai::types::Message::Assistant(Arc::new(
        message.clone(),
    )))
    .unwrap()
}

pub fn append_assistant(harness: &Harness, message: &AssistantMessage) -> String {
    harness
        .session_manager
        .lock()
        .append_message(CoreMessage::new(assistant_json(message)))
        .unwrap()
}

pub fn sync_messages(harness: &Harness) {
    harness.session.refresh_context();
}

pub type AuthHook = Arc<dyn Fn() + Send + Sync>;

struct AmbientBearer {
    on_resolve: Option<AuthHook>,
}

impl ApiKeyAuth for AmbientBearer {
    fn name(&self) -> &str {
        "Faux bearer token"
    }

    fn resolve<'a>(
        &'a self,
        _ctx: &'a dyn AuthContext,
        _credential: Option<&'a ApiKeyCredential>,
        _signal: &'a CancellationToken,
    ) -> AuthFuture<'a, Option<AuthResult>> {
        if let Some(hook) = &self.on_resolve {
            hook();
        }
        Box::pin(async {
            let mut auth = ModelAuth::default();
            auth.headers.insert(
                "Authorization".to_owned(),
                Some("Bearer ambient-token".to_owned()),
            );
            Ok(Some(AuthResult {
                session_env: None,
                auth,
                env: None,
                source: Some("ambient bearer token".to_owned()),
            }))
        })
    }
}

pub fn register_ambient_bearer_provider(harness: &Harness, on_resolve: Option<AuthHook>) {
    let mut provider = ModelProvider::new(
        &harness.model().provider,
        "Faux bearer provider",
        ProviderAuth {
            api_key: Some(Arc::new(AmbientBearer { on_resolve })),
            oauth: None,
        },
    )
    .with_api(&harness.model().api)
    .with_stream({
        let faux = harness.faux.provider.clone();
        Arc::new(move |model, context, options| faux.stream_simple(model, context, options))
    });
    provider.models = harness
        .faux
        .models
        .iter()
        .map(|model| {
            Arc::new(ConfiguredModel {
                model: model.clone(),
                input_limits: None,
                prompt_cache: None,
                wire_order: None,
            })
        })
        .collect();
    harness
        .session
        .model_runtime()
        .lock()
        .register_native_provider(provider)
        .unwrap();
}

pub fn seed_compactable_session(harness: &Harness) {
    harness
        .session
        .settings_manager()
        .lock()
        .apply_overrides(&settings(json!({"compaction": {"keepRecentTokens": 1}})));
    let now = now();
    append_user(harness, "message to compact", now - 1000);
    let mut assistant = assistant_for(
        harness,
        AssistantOptions {
            stop_reason: StopReason::Stop,
            error_message: None,
            total_tokens: 100,
            timestamp: now - 500,
        },
    );
    assistant.content = vec![pixy_ai::providers::faux::faux_text(
        "assistant response to compact",
    )];
    append_assistant(harness, &assistant);
    sync_messages(harness);
}

pub fn use_summary_stream_fn(harness: &Harness, summary: &str) -> Requests {
    let mut response = summary_response(json!([{"type": "text", "text": summary}]), "stop");
    response.usage = usage_of(10);
    let (stream_fn, requests) = scripted_stream_fn(response, Vec::new());
    harness.session.agent().set_stream_fn(stream_fn);
    requests
}

pub fn compaction_ends(harness: &Harness) -> Vec<AgentSessionEvent> {
    harness
        .events
        .lock()
        .iter()
        .filter(|event| matches!(event, AgentSessionEvent::CompactionEnd { .. }))
        .cloned()
        .collect()
}

pub fn compaction_starts(harness: &Harness) -> Vec<CompactionEventReason> {
    harness
        .events
        .lock()
        .iter()
        .filter_map(|event| match event {
            AgentSessionEvent::CompactionStart { reason } => Some(*reason),
            _ => None,
        })
        .collect()
}

pub fn last_compaction_end(
    harness: &Harness,
) -> (
    CompactionEventReason,
    Option<CompactionResult>,
    bool,
    bool,
    Option<String>,
) {
    match compaction_ends(harness).pop() {
        Some(AgentSessionEvent::CompactionEnd {
            reason,
            result,
            aborted,
            will_retry,
            error_message,
        }) => (reason, result, aborted, will_retry, error_message),
        _ => panic!("no compaction_end event"),
    }
}

fn model_options(id: &str, context_window: i64, max_tokens: i64) -> FauxModelDefinition {
    FauxModelDefinition {
        id: id.to_owned(),
        context_window: Some(context_window),
        max_tokens: Some(max_tokens),
        ..Default::default()
    }
}

fn last_text(harness: &Harness) -> Option<String> {
    harness.session.get_last_assistant_text()
}

fn user_texts(harness: &Harness) -> Vec<String> {
    harness
        .session
        .messages()
        .iter()
        .filter(|message| role_of(message) == "user")
        .map(message_text)
        .collect()
}

async fn prompt(harness: &Harness, text: &str) -> Result<(), String> {
    harness.session.prompt(text, PromptOptions::default()).await
}

#[tokio::test]
async fn manually_compacts_using_an_extension_provided_summary() {
    let summary_usage = json!({
        "input": 10, "output": 20, "cacheRead": 30, "cacheWrite": 40, "totalTokens": 100,
        "cost": {"input": 0.1, "output": 0.2, "cacheRead": 0.3, "cacheWrite": 0.4, "total": 1.0},
    });
    let usage_for_hook = summary_usage.clone();
    let harness = create_harness(HarnessOptions {
        settings: Some(settings(json!({"compaction": {"keepRecentTokens": 1}}))),
        extension_factories: vec![factory(move |api| {
            let usage = usage_for_hook.clone();
            api.on_sync::<SessionBeforeCompactEvent>(move |event, _ctx| {
                Ok(Some(SessionBeforeCompactResult {
                    cancel: None,
                    compaction: Some(ExtensionCompaction {
                        summary: "summary from extension".to_owned(),
                        first_kept_entry_id: event.preparation["firstKeptEntryId"]
                            .as_str()
                            .map(str::to_owned),
                        tokens_before: event.preparation["tokensBefore"].as_u64().unwrap(),
                        details: Some(json!({"source": "extension"})),
                        usage: serde_json::from_value(usage.clone()).ok(),
                    }),
                }))
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply("one reply"), reply("two reply")]);
    prompt(&harness, "one").await.unwrap();
    prompt(&harness, "two").await.unwrap();
    let stats_before = harness.session.get_session_stats();

    let result = harness.session.compact(None).await.unwrap();
    let compaction_entries: Vec<_> = harness
        .session_manager
        .lock()
        .get_entries()
        .into_iter()
        .filter(|entry| entry["type"] == "compaction")
        .collect();
    let estimated_after: i64 = harness
        .session
        .messages()
        .iter()
        .map(|message| estimate_tokens(&serde_json::to_value(message).unwrap()))
        .sum();

    assert_eq!(result.summary, "summary from extension");
    assert_eq!(
        serde_json::to_value(result.usage.as_ref().unwrap()).unwrap(),
        serde_json::to_value(serde_json::from_value::<Usage>(summary_usage.clone()).unwrap())
            .unwrap()
    );
    assert_eq!(result.estimated_tokens_after, Some(estimated_after));
    assert_eq!(compaction_entries.len(), 1);
    assert_eq!(
        compaction_entries[0]["usage"],
        serde_json::to_value(serde_json::from_value::<Usage>(summary_usage).unwrap()).unwrap()
    );
    let stats_after = harness.session.get_session_stats();
    assert_eq!(stats_after.tokens.input, stats_before.tokens.input + 10);
    assert_eq!(stats_after.tokens.output, stats_before.tokens.output + 20);
    assert_eq!(
        stats_after.tokens.cache_read,
        stats_before.tokens.cache_read + 30
    );
    assert_eq!(
        stats_after.tokens.cache_write,
        stats_before.tokens.cache_write + 40
    );
    assert_eq!(stats_after.cost, stats_before.cost + 1.0);
    let roles = harness.roles();
    assert_eq!(roles[0], "system");
    assert_eq!(roles[1], "compactionSummary");
}

#[tokio::test]
async fn checkpoints_the_replayed_system_state_and_folds_summarized_and_retained_patches() {
    let harness = create_harness(HarnessOptions::default()).await;
    harness.set_responses(vec![reply("declared")]);
    prompt(&harness, "declare the prompt").await.unwrap();
    let declared = serde_json::to_value(&harness.session.messages()[0]).unwrap();
    assert_eq!(declared["role"], "system");

    let now = now();
    {
        let mut manager = harness.session_manager.lock();
        manager
            .append_message(CoreMessage::new(json!({
                "role": "system", "content": "summarized instruction",
                "sections": {"early": "<early>1</early>"},
                "toolsRemoved": [{"name": "bash"}], "timestamp": now,
            })))
            .unwrap();
    }
    let first_kept = append_user(&harness, "kept before patch", now);
    {
        let mut manager = harness.session_manager.lock();
        manager
            .append_message(CoreMessage::new(json!({
                "role": "system", "content": "retained instruction",
                "sections": {"extra": "<extra>late</extra>"},
                "toolsRemoved": [{"name": "read"}], "timestamp": now,
            })))
            .unwrap();
    }
    append_user(&harness, "kept after patch", now);
    harness
        .session_manager
        .lock()
        .append_compaction(
            "compacted",
            Some(&first_kept),
            100,
            pixy_core::core::session_manager::SummaryMetadata::default(),
        )
        .unwrap();

    let messages = harness
        .session_manager
        .lock()
        .build_session_context()
        .messages;
    let roles: Vec<&str> = messages
        .iter()
        .map(|message| message["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["system", "compactionSummary", "user", "user"]);
    let checkpoint = &messages[0];
    assert_eq!(
        checkpoint["content"],
        "summarized instruction\n\nretained instruction"
    );
    let mut sections = declared["sections"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    sections.insert("early".into(), json!("<early>1</early>"));
    sections.insert("extra".into(), json!("<extra>late</extra>"));
    assert_eq!(checkpoint["sections"], Value::Object(sections));
    let added: Vec<&str> = checkpoint["toolsAdded"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| tool["name"].as_str())
                .collect()
        })
        .unwrap_or_default();
    let active = harness.session.get_active_tool_names();
    let expected: Vec<&str> = active
        .iter()
        .map(String::as_str)
        .filter(|name| *name != "read" && *name != "bash")
        .collect();
    assert_eq!(added, expected);
}

#[tokio::test]
async fn allows_a_queued_prompt_to_start_when_manual_compaction_ends() {
    let harness = create_harness(HarnessOptions {
        settings: Some(settings(json!({"compaction": {"keepRecentTokens": 1}}))),
        extension_factories: vec![compaction_summary("manual compacted")],
        ..Default::default()
    })
    .await;
    seed_compactable_session(&harness);
    harness.set_responses(vec![reply("queued response")]);

    type Queued = Arc<Mutex<Option<tokio::task::JoinHandle<Result<(), String>>>>>;
    let queued: Queued = Arc::new(Mutex::new(None));
    let slot = queued.clone();
    let session = harness.session.clone();
    let compacting_during_end = Arc::new(Mutex::new(Vec::new()));
    let observed = compacting_during_end.clone();
    let unsubscribe = harness.session.subscribe(move |event| {
        if let AgentSessionEvent::CompactionEnd {
            reason: CompactionEventReason::Manual,
            result: Some(_),
            ..
        } = event
        {
            observed.lock().push(session.is_compacting());
            let session = session.clone();
            *slot.lock() = Some(tokio::spawn(async move {
                session
                    .prompt("queued after compaction", PromptOptions::default())
                    .await
            }));
        }
    });

    harness.session.compact(None).await.unwrap();
    let handle = queued
        .lock()
        .take()
        .expect("compaction_end did not start the queued prompt");
    handle.await.unwrap().unwrap();
    unsubscribe();

    assert_eq!(*compacting_during_end.lock(), [false]);
    assert!(user_texts(&harness).contains(&"queued after compaction".to_owned()));
    assert_eq!(last_text(&harness).as_deref(), Some("queued response"));
}

#[tokio::test]
async fn throws_when_compacting_without_a_model() {
    let harness = create_harness(HarnessOptions::default()).await;
    harness.session.agent().set_model(Arc::new(
        serde_json::from_value(json!({
            "id": "unknown", "name": "unknown", "api": "unknown", "provider": "unknown",
            "baseUrl": "", "reasoning": false, "input": ["text"],
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
            "contextWindow": 0, "maxTokens": 0
        }))
        .unwrap(),
    ));

    let error = harness.session.compact(None).await.unwrap_err();
    assert!(error.contains("No model selected"), "{error}");
}

#[tokio::test]
async fn throws_when_compacting_without_configured_auth() {
    let harness = create_harness(HarnessOptions {
        without_configured_auth: true,
        ..Default::default()
    })
    .await;
    seed_compactable_session(&harness);

    let error = harness.session.compact(None).await.unwrap_err();
    assert!(error.contains("No API key found for faux."), "{error}");
}

#[tokio::test]
async fn manually_compacts_with_a_custom_stream_fn_when_registry_auth_is_absent() {
    let harness = create_harness(HarnessOptions {
        without_configured_auth: true,
        ..Default::default()
    })
    .await;
    seed_compactable_session(&harness);
    let requests = use_summary_stream_fn(&harness, "summary from custom stream");

    let result = harness.session.compact(None).await.unwrap();

    assert!(result.summary.contains("summary from custom stream"));
    assert_eq!(requests.len(), 1);
}

#[tokio::test]
async fn manually_compacts_with_provider_resolved_bearer_auth() {
    let harness = create_harness(HarnessOptions {
        without_configured_auth: true,
        ..Default::default()
    })
    .await;
    register_ambient_bearer_provider(&harness, None);
    seed_compactable_session(&harness);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    harness.set_responses(vec![FauxResponseStep::Factory(Arc::new(move |request| {
        sink.lock().push((
            request.options.stream.api_key.clone(),
            request.options.stream.headers.clone(),
        ));
        Box::pin(async {
            Ok(faux_assistant_message(
                "summary with bearer auth",
                FauxAssistantMessageOptions::default(),
            ))
        })
    }))]);

    let result = harness.session.compact(None).await.unwrap();

    assert!(result.summary.contains("summary with bearer auth"));
    let seen = seen.lock();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, None);
    let mut expected = pixy_ai::types::ProviderHeaders::new();
    expected.insert(
        "Authorization".to_owned(),
        Some("Bearer ambient-token".to_owned()),
    );
    assert_eq!(seen[0].1, expected);
    assert_eq!(harness.faux.get_pending_response_count(), 0);
}

#[tokio::test]
async fn uses_the_standalone_compaction_request_context() {
    let harness = create_harness(HarnessOptions {
        settings: Some(settings(json!({"compaction": {"keepRecentTokens": 1}}))),
        ..Default::default()
    })
    .await;
    seed_compactable_session(&harness);
    let requests = use_summary_stream_fn(&harness, "standalone summary");

    harness.session.compact(None).await.unwrap();

    let context = requests.context_json(0);
    assert!(context.contains("# Conversation\\n[User]: message to compact"));
    let options = requests.options(0);
    assert_eq!(
        options.stream.cache_retention,
        Some(pixy_ai::types::CacheRetention::None)
    );
    assert!(options.stream.session_id.is_some());
    assert_ne!(
        options.stream.session_id.as_deref(),
        Some("active-routing-session")
    );
}

#[tokio::test]
async fn persists_usage_from_pi_generated_manual_compaction() {
    let harness = create_harness(HarnessOptions {
        without_configured_auth: true,
        ..Default::default()
    })
    .await;
    seed_compactable_session(&harness);
    use_summary_stream_fn(&harness, "summary from custom stream");

    let result = harness.session.compact(None).await.unwrap();

    let entries: Vec<_> = harness
        .session_manager
        .lock()
        .get_entries()
        .into_iter()
        .filter(|entry| entry["type"] == "compaction")
        .collect();
    let expected = serde_json::to_value(usage_of(10)).unwrap();
    assert_eq!(
        serde_json::to_value(result.usage.unwrap()).unwrap(),
        expected
    );
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["usage"], expected);
}

#[tokio::test]
async fn auto_compacts_with_a_custom_stream_fn_when_registry_auth_is_absent() {
    let harness = create_harness(HarnessOptions {
        without_configured_auth: true,
        ..Default::default()
    })
    .await;
    seed_compactable_session(&harness);
    let requests = use_summary_stream_fn(&harness, "auto summary from custom stream");

    harness
        .session
        .run_auto_compaction(CompactionEventReason::Threshold, false)
        .await;

    let entries: Vec<_> = harness
        .session_manager
        .lock()
        .get_entries()
        .into_iter()
        .filter(|entry| entry["type"] == "compaction")
        .collect();
    let (_, result, ..) = last_compaction_end(&harness);
    assert_eq!(entries.len(), 1);
    assert!(result.unwrap().estimated_tokens_after.unwrap() > 0);
    assert_eq!(requests.len(), 1);
}

#[tokio::test]
async fn notifies_extensions_when_auto_compaction_fails() {
    type Failure = (CompactionEventReason, Option<String>, bool, bool, bool);
    let failed: Arc<Mutex<Vec<Failure>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = failed.clone();
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let sink = sink.clone();
            api.on_sync::<SessionCompactFailedEvent>(move |event, _ctx| {
                sink.lock().push((
                    match event.reason {
                        pixy_core::core::extensions::CompactionReason::Manual => {
                            CompactionEventReason::Manual
                        }
                        pixy_core::core::extensions::CompactionReason::Threshold => {
                            CompactionEventReason::Threshold
                        }
                        pixy_core::core::extensions::CompactionReason::Overflow => {
                            CompactionEventReason::Overflow
                        }
                    },
                    event.error_message.clone(),
                    event.aborted,
                    event.will_retry,
                    event.from_extension,
                ));
                Ok(None)
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    seed_compactable_session(&harness);
    let failing: pixy_agent::types::StreamFn = Arc::new(|_, _, _| {
        Box::pin(async {
            Err(pixy_ai::types::StreamError::new(
                "summary generator blew up",
            ))
        })
    });
    harness.session.agent().set_stream_fn(failing);

    let proceed = harness
        .session
        .run_auto_compaction(CompactionEventReason::Threshold, false)
        .await;

    assert!(!proceed);
    let (reason, _, aborted, will_retry, error_message) = last_compaction_end(&harness);
    assert_eq!(reason, CompactionEventReason::Threshold);
    assert!(!aborted);
    assert!(!will_retry);
    let expected = "Auto-compaction failed: summary generator blew up".to_owned();
    assert_eq!(error_message, Some(expected.clone()));
    assert_eq!(
        *failed.lock(),
        [(
            CompactionEventReason::Threshold,
            Some(expected),
            false,
            false,
            false
        )]
    );
}

#[tokio::test]
async fn compacts_and_resumes_after_a_length_stop_below_the_desired_output_limit() {
    let harness = create_harness(HarnessOptions {
        models: vec![model_options("faux-1", 1000, 100)],
        settings: Some(settings(
            json!({"compaction": {"keepRecentTokens": 1, "reserveTokens": 0}}),
        )),
        extension_factories: vec![compaction_summary("overflow compacted")],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![
        reply_with("partial response", StopReason::Length),
        reply("completed response"),
    ]);

    prompt(&harness, &"x".repeat(5000)).await.unwrap();

    assert_eq!(harness.faux.state().call_count, 2);
    let (reason, _, aborted, will_retry, _) = last_compaction_end(&harness);
    assert_eq!(reason, CompactionEventReason::Overflow);
    assert!(!aborted);
    assert!(will_retry);
    assert_eq!(last_text(&harness).as_deref(), Some("completed response"));
}

fn large_tool(
    name: &str,
    size: usize,
    terminate: bool,
) -> pixy_core::core::extensions::ToolDefinition {
    let text = format!("large-tool-result:{}", "x".repeat(size));
    text_tool(name, move |_args| {
        let text = text.clone();
        Box::pin(async move {
            let mut result = text_result(text);
            if terminate {
                result.terminate = Some(true);
            }
            Ok(result)
        })
    })
}

async fn oversized_tool_result(model_override: bool) {
    let order: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
    let observed: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let (order_hook, observed_hook) = (order.clone(), observed.clone());
    let compaction_settings = if model_override {
        json!({"compaction": {
            "enabled": true, "reserveTokens": 0, "keepRecentTokens": 20000,
            "modelOverrides": {"faux/faux-1": {"reserveTokens": 400, "keepRecentTokens": 1750}},
        }})
    } else {
        json!({"compaction": {"enabled": true, "reserveTokens": 400, "keepRecentTokens": 1750}})
    };
    let harness = create_harness(HarnessOptions {
        models: vec![model_options("faux-1", 2600, 100)],
        settings: Some(settings(compaction_settings)),
        tools: vec![large_tool("large_result", 8000, false)],
        extension_factories: vec![factory(move |api| {
            let (order, observed) = (order_hook.clone(), observed_hook.clone());
            api.on_sync::<SessionBeforeCompactEvent>(move |event, _ctx| {
                order.lock().push("compaction");
                observed.lock().push(event.preparation["settings"].clone());
                Ok(Some(SessionBeforeCompactResult {
                    cancel: None,
                    compaction: Some(ExtensionCompaction {
                        summary: "compacted history".to_owned(),
                        first_kept_entry_id: event.preparation["firstKeptEntryId"]
                            .as_str()
                            .map(str::to_owned),
                        tokens_before: event.preparation["tokensBefore"].as_u64().unwrap_or(0),
                        details: Some(json!({})),
                        usage: None,
                    }),
                }))
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    let resumed: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let (resumed_sink, order_provider) = (resumed.clone(), order.clone());
    harness.set_responses(vec![
        reply(&format!("old-history:{}", "a".repeat(800))),
        reply(&format!("recent-history:{}", "b".repeat(800))),
        tool_reply("large_result"),
        FauxResponseStep::Factory(Arc::new(move |request| {
            let (resumed, order) = (resumed_sink.clone(), order_provider.clone());
            Box::pin(async move {
                order.lock().push("provider");
                *resumed.lock() = serde_json::to_string(&request.context.messages).unwrap();
                Ok(faux_assistant_message(
                    "finished after compaction",
                    FauxAssistantMessageOptions::default(),
                ))
            })
        })),
    ]);

    prompt(&harness, "seed old history").await.unwrap();
    prompt(&harness, "seed recent history").await.unwrap();
    let starts_before = harness
        .event_names()
        .iter()
        .filter(|name| **name == "agent_start")
        .count();
    prompt(&harness, "run the large tool").await.unwrap();

    assert_eq!(order.lock()[..2], ["compaction", "provider"]);
    assert_eq!(
        observed.lock()[0],
        json!({"enabled": true, "reserveTokens": 400, "keepRecentTokens": 1750})
    );
    let starts_after = harness
        .event_names()
        .iter()
        .filter(|name| **name == "agent_start")
        .count();
    assert_eq!(starts_after, starts_before + 1);
    assert_eq!(
        compaction_starts(&harness).last(),
        Some(&CompactionEventReason::Threshold)
    );
    let request = resumed.lock().clone();
    assert!(request.contains("compacted history"));
    assert!(request.contains("large-tool-result"));
    assert_eq!(
        last_text(&harness).as_deref(),
        Some("finished after compaction")
    );
}

#[tokio::test]
async fn compacts_after_an_oversized_tool_result_in_the_same_run_without_model_override() {
    oversized_tool_result(false).await;
}

#[tokio::test]
async fn compacts_after_an_oversized_tool_result_in_the_same_run_with_model_override() {
    oversized_tool_result(true).await;
}

#[tokio::test]
async fn includes_steering_queued_during_compaction_in_the_resumed_assistant_request() {
    let started = Arc::new(Notify::new());
    let released = Arc::new(Notify::new());
    let (started_hook, released_hook) = (started.clone(), released.clone());
    let harness = create_harness(HarnessOptions {
        models: vec![model_options("faux-1", 2600, 100)],
        settings: Some(settings(
            json!({"compaction": {"enabled": true, "reserveTokens": 400, "keepRecentTokens": 1750}}),
        )),
        tools: vec![large_tool("large_result", 6800, false)],
        extension_factories: vec![factory(move |api| {
            let (started, released) = (started_hook.clone(), released_hook.clone());
            api.on::<SessionBeforeCompactEvent>(move |event, _ctx| {
                let (started, released) = (started.clone(), released.clone());
                let first_kept = event.preparation["firstKeptEntryId"]
                    .as_str()
                    .map(str::to_owned);
                let tokens_before = event.preparation["tokensBefore"].as_u64().unwrap_or(0);
                Box::pin(async move {
                    started.notify_one();
                    released.notified().await;
                    Ok(Some(SessionBeforeCompactResult {
                        cancel: None,
                        compaction: Some(ExtensionCompaction {
                            summary: "compacted history".to_owned(),
                            first_kept_entry_id: first_kept,
                            tokens_before,
                            details: Some(json!({})),
                            usage: None,
                        }),
                    }))
                })
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    let resumed: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let resumed_sink = resumed.clone();
    harness.set_responses(vec![
        reply(&format!("old-history:{}", "a".repeat(800))),
        reply(&format!("recent-history:{}", "b".repeat(800))),
        tool_reply("large_result"),
        FauxResponseStep::Factory(Arc::new(move |request| {
            let resumed = resumed_sink.clone();
            Box::pin(async move {
                *resumed.lock() = serde_json::to_string(&request.context.messages).unwrap();
                Ok(faux_assistant_message(
                    "finished after compaction",
                    FauxAssistantMessageOptions::default(),
                ))
            })
        })),
        reply("finished after delayed steering"),
    ]);

    prompt(&harness, "seed old history").await.unwrap();
    prompt(&harness, "seed recent history").await.unwrap();
    let session = harness.session.clone();
    let run = tokio::spawn(async move {
        session
            .prompt("run the large tool", PromptOptions::default())
            .await
    });
    started.notified().await;
    harness
        .session
        .steer("change direction", None, None)
        .await
        .unwrap();
    released.notify_one();
    run.await.unwrap().unwrap();

    assert!(resumed.lock().contains("change direction"));
    assert_eq!(harness.faux.state().call_count, 4);
}

#[tokio::test]
async fn does_not_compact_after_a_terminating_tool_result() {
    let harness = create_harness(HarnessOptions {
        models: vec![model_options("faux-1", 2600, 100)],
        settings: Some(settings(
            json!({"compaction": {"enabled": true, "reserveTokens": 400, "keepRecentTokens": 1750}}),
        )),
        tools: vec![large_tool("terminate_with_large_result", 6800, true)],
        extension_factories: vec![compaction_summary("unexpected compaction")],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![
        reply(&format!("old-history:{}", "a".repeat(800))),
        reply(&format!("recent-history:{}", "b".repeat(800))),
        tool_reply("terminate_with_large_result"),
    ]);

    prompt(&harness, "seed old history").await.unwrap();
    prompt(&harness, "seed recent history").await.unwrap();
    prompt(&harness, "run the terminating tool").await.unwrap();

    assert!(compaction_starts(&harness).is_empty());
    assert!(
        harness
            .session_manager
            .lock()
            .get_entries()
            .iter()
            .all(|entry| entry["type"] != "compaction")
    );
    assert_eq!(harness.pending_responses(), 0);
}

#[tokio::test]
async fn does_not_compact_when_a_length_stop_reaches_the_desired_output_limit() {
    let harness = create_harness(HarnessOptions {
        models: vec![model_options("faux-1", 1_000_000, 100)],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply_with(&"x".repeat(400), StopReason::Length)]);

    prompt(&harness, "hello").await.unwrap();

    assert_eq!(harness.faux.state().call_count, 1);
    assert!(compaction_starts(&harness).is_empty());
}

#[tokio::test]
async fn stops_after_one_compact_and_retry_when_a_second_response_is_also_truncated() {
    let harness = create_harness(HarnessOptions {
        models: vec![model_options("faux-1", 1_000_000, 100)],
        settings: Some(settings(
            json!({"compaction": {"keepRecentTokens": 1, "reserveTokens": 0}}),
        )),
        extension_factories: vec![compaction_summary("overflow compacted")],
        ..Default::default()
    })
    .await;
    let truncated = |text: String| {
        FauxResponseStep::Factory(Arc::new(move |_request| {
            let text = text.clone();
            Box::pin(async move {
                Ok(faux_assistant_message(
                    text.as_str(),
                    FauxAssistantMessageOptions {
                        stop_reason: Some(StopReason::Length),
                        timestamp: Some(now() + 10_000),
                        ..Default::default()
                    },
                ))
            }) as BoxFuture<'static, _>
        }))
    };
    harness.set_responses(vec![truncated("x".repeat(64)), truncated("y".repeat(64))]);

    prompt(&harness, &"x".repeat(5000)).await.unwrap();

    assert_eq!(harness.faux.state().call_count, 2);
    let overflow_starts = compaction_starts(&harness)
        .into_iter()
        .filter(|reason| *reason == CompactionEventReason::Overflow)
        .count();
    assert_eq!(overflow_starts, 1);
    let (.., error_message) = last_compaction_end(&harness);
    assert_eq!(
        error_message.as_deref(),
        Some("Truncated response recovery failed after one compact-and-retry attempt.")
    );
}

pub fn recording_runner(
    calls: Arc<Mutex<Vec<(CompactionEventReason, bool)>>>,
) -> Box<dyn Fn(CompactionEventReason, bool) -> BoxFuture<'static, bool> + Send + Sync + 'static> {
    Box::new(move |reason, will_retry| {
        calls.lock().push((reason, will_retry));
        Box::pin(async { false })
    })
}

fn compaction_error_messages(harness: &Harness) -> Vec<String> {
    compaction_ends(harness)
        .into_iter()
        .filter_map(|event| match event {
            AgentSessionEvent::CompactionEnd { error_message, .. } => error_message,
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn keeps_overflow_wording_when_a_repeated_length_stop_fills_the_context_window() {
    let harness = create_harness(HarnessOptions {
        models: vec![model_options("faux-1", 100, 100)],
        ..Default::default()
    })
    .await;
    let message = assistant_for(
        &harness,
        AssistantOptions {
            stop_reason: StopReason::Length,
            error_message: None,
            total_tokens: 100,
            timestamp: now(),
        },
    );
    let calls = Arc::new(Mutex::new(Vec::new()));
    let runner = recording_runner(calls.clone());

    harness
        .session
        .check_compaction_with(&message, true, &*runner)
        .await;
    let mut repeated = message.clone();
    repeated.timestamp = now() + 1;
    harness
        .session
        .check_compaction_with(&repeated, true, &*runner)
        .await;

    assert_eq!(calls.lock().len(), 1);
    assert!(compaction_error_messages(&harness).contains(
        &"Context overflow recovery failed after one compact-and-retry attempt. Try reducing context or switching to a larger-context model."
            .to_owned()
    ));
}

async fn abortable_compaction_harness() -> (Harness, Arc<Notify>) {
    let started = Arc::new(Notify::new());
    let hook_started = started.clone();
    let harness = create_harness(HarnessOptions {
        settings: Some(settings(json!({"compaction": {"keepRecentTokens": 1}}))),
        extension_factories: vec![factory(move |api| {
            let started = hook_started.clone();
            api.on::<SessionBeforeCompactEvent>(move |event, _ctx| {
                let started = started.clone();
                let signal = event.signal.clone();
                Box::pin(async move {
                    started.notify_one();
                    signal.cancelled().await;
                    Ok(Some(SessionBeforeCompactResult {
                        cancel: Some(true),
                        compaction: None,
                    }))
                })
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    seed_compactable_session(&harness);
    (harness, started)
}

#[tokio::test]
async fn cancels_in_progress_manual_compaction_when_abort_compaction_is_called() {
    let (harness, started) = abortable_compaction_harness().await;

    let session = harness.session.clone();
    let compact = tokio::spawn(async move { session.compact(None).await });
    started.notified().await;
    harness.session.abort_compaction();

    let error = compact.await.unwrap().unwrap_err();
    assert!(error.contains("Compaction cancelled"), "{error}");
}

#[tokio::test]
async fn aborts_an_in_progress_manual_compaction_and_waits_until_the_session_is_idle() {
    let (harness, started) = abortable_compaction_harness().await;
    harness.set_responses(vec![reply("continued")]);

    let session = harness.session.clone();
    let compact = tokio::spawn(async move { session.compact(None).await });
    started.notified().await;
    harness.session.abort().await;
    let error = compact.await.unwrap().unwrap_err();
    assert!(error.contains("Compaction cancelled"), "{error}");

    let (reason, _, aborted, ..) = last_compaction_end(&harness);
    assert_eq!(reason, CompactionEventReason::Manual);
    assert!(aborted);
    assert!(!harness.session.is_compacting());
    assert!(harness.session.is_idle());

    prompt(&harness, "next prompt").await.unwrap();
    assert_eq!(last_text(&harness).as_deref(), Some("continued"));
}

#[tokio::test(start_paused = true)]
async fn resumes_after_threshold_compaction_when_only_agent_level_queued_messages_exist() {
    let harness = create_harness(HarnessOptions {
        settings: Some(settings(json!({"compaction": {"keepRecentTokens": 1}}))),
        extension_factories: vec![compaction_summary("auto compacted")],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply("one"), reply("two")]);
    prompt(&harness, "first").await.unwrap();
    prompt(&harness, "second").await.unwrap();

    harness
        .session
        .agent()
        .follow_up(pixy_agent::types::AgentMessage::Custom(Arc::new(json!({
            "role": "custom", "customType": "test",
            "content": [{"type": "text", "text": "queued custom"}],
            "display": false, "timestamp": now(),
        }))));

    assert!(
        harness
            .session
            .run_auto_compaction(CompactionEventReason::Threshold, false)
            .await
    );
}

#[tokio::test]
async fn does_not_retry_overflow_recovery_more_than_once() {
    let harness = create_harness(HarnessOptions::default()).await;
    let message = assistant_for(
        &harness,
        AssistantOptions {
            stop_reason: StopReason::Error,
            error_message: Some("prompt is too long"),
            total_tokens: 0,
            timestamp: now(),
        },
    );
    let calls = Arc::new(Mutex::new(Vec::new()));
    let runner = recording_runner(calls.clone());

    harness
        .session
        .check_compaction_with(&message, true, &*runner)
        .await;
    let mut repeated = message.clone();
    repeated.timestamp = now() + 1;
    harness
        .session
        .check_compaction_with(&repeated, true, &*runner)
        .await;

    assert_eq!(calls.lock().len(), 1);
    assert!(compaction_error_messages(&harness).contains(
        &"Context overflow recovery failed after one compact-and-retry attempt. Try reducing context or switching to a larger-context model."
            .to_owned()
    ));
}

#[tokio::test]
async fn compacts_successful_overflow_responses_without_retrying() {
    let harness = create_harness(HarnessOptions {
        settings: Some(settings(
            json!({"compaction": {"enabled": true, "keepRecentTokens": 1, "reserveTokens": 0}}),
        )),
        models: vec![model_options("faux-1", 1, 100)],
        extension_factories: vec![compaction_summary("successful overflow compacted")],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply("completed answer")]);

    prompt(&harness, "hello").await.unwrap();

    let (reason, _, aborted, will_retry, _) = last_compaction_end(&harness);
    assert_eq!(reason, CompactionEventReason::Overflow);
    assert!(!aborted);
    assert!(!will_retry);
    assert_eq!(harness.faux.state().call_count, 1);
}

#[tokio::test]
async fn ignores_stale_pre_compaction_assistant_usage_on_pre_prompt_checks() {
    let harness = create_harness(HarnessOptions::default()).await;
    let stale_timestamp = now() - 10_000;
    let stale = assistant_for(
        &harness,
        AssistantOptions {
            stop_reason: StopReason::Stop,
            error_message: None,
            total_tokens: 610_000,
            timestamp: stale_timestamp,
        },
    );
    append_user(&harness, "before compaction", stale_timestamp - 1000);
    append_assistant(&harness, &stale);
    let first_kept = harness.session_manager.lock().get_entries()[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    harness
        .session_manager
        .lock()
        .append_compaction(
            "summary",
            Some(&first_kept),
            stale.usage.total_tokens as u64,
            pixy_core::core::session_manager::SummaryMetadata {
                from_hook: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
    append_user(&harness, "after compaction", now());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let runner = recording_runner(calls.clone());

    harness
        .session
        .check_compaction_with(&stale, false, &*runner)
        .await;

    assert!(calls.lock().is_empty());
}

fn agent_messages(values: Vec<Value>) -> Vec<pixy_agent::types::AgentMessage> {
    values
        .into_iter()
        .map(|value| serde_json::from_value(value).unwrap())
        .collect()
}

#[tokio::test]
async fn triggers_threshold_compaction_for_error_messages_using_the_last_successful_usage() {
    let harness = create_harness(HarnessOptions::default()).await;
    let successful = assistant_for(
        &harness,
        AssistantOptions {
            stop_reason: StopReason::Stop,
            error_message: None,
            total_tokens: 190_000,
            timestamp: now(),
        },
    );
    let failed = assistant_for(
        &harness,
        AssistantOptions {
            stop_reason: StopReason::Error,
            error_message: Some("529 overloaded"),
            total_tokens: 0,
            timestamp: now() + 1000,
        },
    );
    harness.session.agent().set_messages(agent_messages(vec![
        json!({"role": "user", "content": [{"type": "text", "text": "hello"}], "timestamp": now() - 1000}),
        assistant_json(&successful),
        json!({"role": "user", "content": [{"type": "text", "text": "retry"}], "timestamp": now() + 500}),
        assistant_json(&failed),
    ]));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let runner = recording_runner(calls.clone());

    harness
        .session
        .check_compaction_with(&failed, true, &*runner)
        .await;

    assert_eq!(*calls.lock(), [(CompactionEventReason::Threshold, false)]);
}

#[tokio::test]
async fn does_not_trigger_threshold_compaction_for_error_messages_when_no_prior_usage_exists() {
    let harness = create_harness(HarnessOptions::default()).await;
    let failed = assistant_for(
        &harness,
        AssistantOptions {
            stop_reason: StopReason::Error,
            error_message: Some("529 overloaded"),
            total_tokens: 0,
            timestamp: now(),
        },
    );
    harness.session.agent().set_messages(agent_messages(vec![
        json!({"role": "user", "content": [{"type": "text", "text": "hello"}], "timestamp": now() - 1000}),
        assistant_json(&failed),
    ]));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let runner = recording_runner(calls.clone());

    harness
        .session
        .check_compaction_with(&failed, true, &*runner)
        .await;

    assert!(calls.lock().is_empty());
}

#[tokio::test]
async fn does_not_trigger_threshold_compaction_when_only_kept_pre_compaction_usage_exists() {
    let harness = create_harness(HarnessOptions::default()).await;
    let pre_compaction = now() - 10_000;
    let kept = assistant_for(
        &harness,
        AssistantOptions {
            stop_reason: StopReason::Stop,
            error_message: None,
            total_tokens: 190_000,
            timestamp: pre_compaction,
        },
    );
    append_user(&harness, "before compaction", pre_compaction - 1000);
    append_assistant(&harness, &kept);
    let first_kept = harness.session_manager.lock().get_entries()[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    harness
        .session_manager
        .lock()
        .append_compaction(
            "summary",
            Some(&first_kept),
            kept.usage.total_tokens as u64,
            pixy_core::core::session_manager::SummaryMetadata {
                from_hook: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
    let failed = assistant_for(
        &harness,
        AssistantOptions {
            stop_reason: StopReason::Error,
            error_message: Some("529 overloaded"),
            total_tokens: 0,
            timestamp: now(),
        },
    );
    harness.session.agent().set_messages(agent_messages(vec![
        json!({"role": "user", "content": [{"type": "text", "text": "kept user"}], "timestamp": pre_compaction - 1000}),
        assistant_json(&kept),
        json!({"role": "user", "content": [{"type": "text", "text": "new prompt"}], "timestamp": now() - 500}),
        assistant_json(&failed),
    ]));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let runner = recording_runner(calls.clone());

    harness
        .session
        .check_compaction_with(&failed, true, &*runner)
        .await;

    assert!(calls.lock().is_empty());
}

#[tokio::test]
async fn does_not_trigger_threshold_compaction_below_the_threshold_or_when_disabled() {
    let below = create_harness(HarnessOptions {
        settings: Some(settings(
            json!({"compaction": {"enabled": true, "reserveTokens": 1000}}),
        )),
        models: vec![model_options("faux-1", 200_000, 8192)],
        ..Default::default()
    })
    .await;
    let disabled = create_harness(HarnessOptions {
        settings: Some(settings(json!({"compaction": {"enabled": false}}))),
        ..Default::default()
    })
    .await;
    let below_calls = Arc::new(Mutex::new(Vec::new()));
    let disabled_calls = Arc::new(Mutex::new(Vec::new()));
    let below_runner = recording_runner(below_calls.clone());
    let disabled_runner = recording_runner(disabled_calls.clone());

    let below_message = assistant_for(
        &below,
        AssistantOptions {
            stop_reason: StopReason::Stop,
            error_message: None,
            total_tokens: 1_000,
            timestamp: now(),
        },
    );
    let disabled_message = assistant_for(
        &disabled,
        AssistantOptions {
            stop_reason: StopReason::Stop,
            error_message: None,
            total_tokens: 1_000_000,
            timestamp: now(),
        },
    );
    below
        .session
        .check_compaction_with(&below_message, true, &*below_runner)
        .await;
    disabled
        .session
        .check_compaction_with(&disabled_message, true, &*disabled_runner)
        .await;

    assert!(below_calls.lock().is_empty());
    assert!(disabled_calls.lock().is_empty());
}

#[tokio::test]
async fn throws_when_prompted_during_manual_compaction() {
    let started = Arc::new(Notify::new());
    let released = Arc::new(Notify::new());
    let (started_hook, released_hook) = (started.clone(), released.clone());
    let harness = create_harness(HarnessOptions {
        settings: Some(settings(json!({"compaction": {"keepRecentTokens": 1}}))),
        extension_factories: vec![factory(move |api| {
            let (started, released) = (started_hook.clone(), released_hook.clone());
            api.on::<SessionBeforeCompactEvent>(move |event, _ctx| {
                let (started, released) = (started.clone(), released.clone());
                let first_kept = event.preparation["firstKeptEntryId"]
                    .as_str()
                    .map(str::to_owned);
                let tokens_before = event.preparation["tokensBefore"].as_u64().unwrap_or(0);
                Box::pin(async move {
                    started.notify_one();
                    released.notified().await;
                    Ok(Some(SessionBeforeCompactResult {
                        cancel: None,
                        compaction: Some(ExtensionCompaction {
                            summary: "manual compacted".to_owned(),
                            first_kept_entry_id: first_kept,
                            tokens_before,
                            details: Some(json!({})),
                            usage: None,
                        }),
                    }))
                })
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply("one"), reply("two")]);
    prompt(&harness, "first").await.unwrap();
    prompt(&harness, "second").await.unwrap();

    let session = harness.session.clone();
    let compact = tokio::spawn(async move { session.compact(None).await });
    started.notified().await;

    let error = prompt(&harness, "third").await.unwrap_err();
    released.notify_one();
    compact.await.unwrap().unwrap();

    assert_eq!(
        error,
        "Cannot submit a prompt while compaction is in progress. Wait for compaction to finish and retry."
    );
}

#[tokio::test]
async fn keeps_a_newer_manual_compaction_reserved_when_an_older_one_finishes_its_failure_hook() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let hook_entered = Arc::new(Notify::new());
    let hook_release = Arc::new(Notify::new());
    let second_gate = Arc::new(Notify::new());
    let second_started = Arc::new(Notify::new());
    let before_calls = Arc::new(AtomicUsize::new(0));
    let failed_calls = Arc::new(AtomicUsize::new(0));
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory({
            let (hook_entered, hook_release) = (hook_entered.clone(), hook_release.clone());
            let (second_gate, second_started) = (second_gate.clone(), second_started.clone());
            let (before_calls, failed_calls) = (before_calls.clone(), failed_calls.clone());
            move |api| {
                let (second_gate, second_started) = (second_gate.clone(), second_started.clone());
                let before_calls = before_calls.clone();
                api.on::<SessionBeforeCompactEvent>(move |_event, _ctx| {
                    let (second_gate, second_started) =
                        (second_gate.clone(), second_started.clone());
                    let call = before_calls.fetch_add(1, Ordering::SeqCst);
                    Box::pin(async move {
                        if call == 1 {
                            second_started.notify_one();
                            second_gate.notified().await;
                        }
                        Ok(None)
                    })
                })?;
                let (hook_entered, hook_release) = (hook_entered.clone(), hook_release.clone());
                let failed_calls = failed_calls.clone();
                api.on::<SessionCompactFailedEvent>(move |_event, _ctx| {
                    let (hook_entered, hook_release) = (hook_entered.clone(), hook_release.clone());
                    let call = failed_calls.fetch_add(1, Ordering::SeqCst);
                    Box::pin(async move {
                        if call == 0 {
                            hook_entered.notify_one();
                            hook_release.notified().await;
                        }
                        Ok(None)
                    })
                })?;
                Ok(())
            }
        })],
        ..Default::default()
    })
    .await;
    seed_compactable_session(&harness);
    let failing: pixy_agent::types::StreamFn = Arc::new(|_, _, _| {
        Box::pin(async {
            Err(pixy_ai::types::StreamError::new(
                "summary generator blew up",
            ))
        })
    });
    harness.session.agent().set_stream_fn(failing);

    let first = tokio::spawn({
        let session = harness.session.clone();
        async move { session.compact(None).await }
    });
    hook_entered.notified().await;
    let second = tokio::spawn({
        let session = harness.session.clone();
        async move { session.compact(None).await }
    });
    second_started.notified().await;

    hook_release.notify_one();
    assert!(first.await.unwrap().is_err());

    let error = harness
        .session
        .prompt("while the second compaction runs", Default::default())
        .await
        .unwrap_err();
    assert!(error.contains("compaction is in progress"), "{error}");
    second_gate.notify_one();
    assert!(second.await.unwrap().is_err());
}
