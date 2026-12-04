use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicI64, Ordering},
    },
    time::Duration,
};

use futures::future::BoxFuture;
use pixy_agent::StreamFn;
use pixy_ai::{
    cache_warming::{
        CacheWarmingAction, CacheWarmingDecision, CacheWarmingPhase, get_cache_warming_delay_ms,
        get_prompt_cache_ttl_ms, is_cache_warming_replayable,
    },
    providers::all::get_builtin_model,
    types::{
        AssistantMessage, AssistantMessageEventStream, CacheRetention, Model, ModelPromptCache,
        SimpleStreamOptions, StreamError, ThinkingLevel, TranscriptContext,
    },
    utils::event_stream::SharedAssistantMessage,
};
use pixy_core::core::{
    cache_warmer::{
        CacheWarmDecide, CacheWarmRequest, CacheWarmer, CacheWarmingState, CacheWarmingStatus,
        format_cache_warming_status, format_cache_warming_usage,
    },
    extensions::{CacheWarmingAction as ExtensionAction, CacheWarmingDecisionEvent},
    messages::AgentMessage,
    session_manager::{
        NewSessionOptions, SessionEntry, SessionManager, SharedSession, share_session,
    },
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::oneshot;

use crate::{
    summary_support::{assistant_message_with_usage, mock_usage},
    support::environment,
};

fn cached(id_provider: (&str, &str), short: f64, long: f64) -> Arc<Model> {
    let mut model =
        (*get_builtin_model(id_provider.0, id_provider.1).expect("builtin model")).clone();
    model.prompt_cache = Some(ModelPromptCache {
        short: Some(short),
        long: Some(long),
    });
    Arc::new(model)
}

fn adaptive() -> Arc<Model> {
    cached(("anthropic", "claude-opus-4-6"), 300.0, 3600.0)
}

fn budget() -> Arc<Model> {
    cached(("anthropic", "claude-haiku-4-5"), 300.0, 3600.0)
}

fn openai() -> Arc<Model> {
    cached(("openai", "gpt-5"), 300.0, 86_400.0)
}

fn unknown() -> Arc<Model> {
    let mut model = (*adaptive()).clone();
    model.prompt_cache = None;
    Arc::new(model)
}

fn warm_usage() -> Value {
    json!({
        "input": 0, "output": 1, "cacheRead": 100, "cacheWrite": 0, "totalTokens": 101,
        "cost": {"input": 0, "output": 0, "cacheRead": 0.01, "cacheWrite": 0, "total": 0.01},
    })
}

fn response(model: &Model, stop_reason: &str) -> AssistantMessage {
    serde_json::from_value(json!({
        "content": [], "api": model.api, "provider": model.provider, "model": model.id,
        "usage": warm_usage(), "stopReason": stop_reason, "timestamp": 0,
    }))
    .unwrap()
}

type Calls = Arc<Mutex<Vec<(Arc<Model>, SimpleStreamOptions)>>>;
type Events = Arc<Mutex<Vec<CacheWarmingDecisionEvent>>>;
type Warmed = Arc<Mutex<Vec<SessionEntry>>>;
type Decider =
    Arc<dyn Fn(CacheWarmingDecisionEvent) -> BoxFuture<'static, CacheWarmingAction> + Send + Sync>;
type Responder = Arc<dyn Fn(Arc<Model>) -> BoxFuture<'static, AssistantMessage> + Send + Sync>;

struct Fixture {
    warmer: CacheWarmer,
    calls: Calls,
    events: Events,
    warmed: Warmed,
    mode: Arc<Mutex<String>>,
    session: SharedSession,
    offset: Arc<AtomicI64>,
    _dir: TempDir,
}

#[derive(Default)]
struct Setup {
    result: Option<Responder>,
    decide: Option<Decider>,
    mode: Option<&'static str>,
    prompt_tokens: Option<i64>,
}

fn to_extension(action: CacheWarmingAction) -> ExtensionAction {
    match action {
        CacheWarmingAction::Warm => ExtensionAction::Warm,
        CacheWarmingAction::Stop => ExtensionAction::Stop,
    }
}

fn from_extension(action: ExtensionAction) -> CacheWarmingAction {
    match action {
        ExtensionAction::Warm => CacheWarmingAction::Warm,
        ExtensionAction::Stop => CacheWarmingAction::Stop,
    }
}

fn fixture(setup: Setup) -> Fixture {
    let dir = TempDir::new().unwrap();
    let session = share_session(
        SessionManager::in_memory(
            &environment(dir.path(), []),
            NewSessionOptions::default(),
            Vec::new(),
        )
        .unwrap(),
    );
    let tokens = setup.prompt_tokens.unwrap_or(100_000);
    session
        .lock()
        .append_message(assistant_message_with_usage(
            "reply",
            mock_usage(0, 10, tokens, 0),
        ))
        .unwrap();
    let calls: Calls = Arc::default();
    let events: Events = Arc::default();
    let warmed: Warmed = Arc::default();
    let result: Responder = setup.result.unwrap_or_else(|| {
        Arc::new(|model: Arc<Model>| Box::pin(async move { response(&model, "length") }))
    });
    let recorded = calls.clone();
    let stream: StreamFn = Arc::new(
        move |model: Arc<Model>, _context: TranscriptContext, options: SimpleStreamOptions| {
            recorded.lock().unwrap().push((model.clone(), options));
            let result = result.clone();
            Box::pin(async move {
                let (sender, stream) = AssistantMessageEventStream::channel();
                tokio::spawn(async move {
                    let message = result(model).await;
                    sender.end(SharedAssistantMessage::new(message));
                });
                Ok::<_, StreamError>(stream)
            })
        },
    );
    let mode = Arc::new(Mutex::new(setup.mode.unwrap_or("idle").to_owned()));
    let seen = events.clone();
    let decide = setup.decide;
    let decider: CacheWarmDecide = Arc::new(move |event: CacheWarmingDecisionEvent| {
        seen.lock().unwrap().push(event);
        let decide = decide.clone();
        Box::pin(async move {
            match decide {
                Some(decide) => decide(event).await,
                None => from_extension(event.action),
            }
        })
    });
    let offset = Arc::new(AtomicI64::new(0));
    let started = tokio::time::Instant::now();
    let shift = offset.clone();
    let mode_reader = mode.clone();
    let warmer = CacheWarmer::new(
        stream,
        session.clone(),
        Arc::new(move || mode_reader.lock().unwrap().clone()),
        Some(decider),
        Some(Arc::new(move || {
            (started.elapsed().as_millis() as i64 + shift.load(Ordering::SeqCst)) as f64
        })),
    );
    let sink = warmed.clone();
    warmer.set_on_warmed(Some(Arc::new(move |entry| {
        sink.lock().unwrap().push(entry)
    })));
    Fixture {
        warmer,
        calls,
        events,
        warmed,
        mode,
        session,
        offset,
        _dir: dir,
    }
}

fn request(model: Arc<Model>, options: SimpleStreamOptions) -> CacheWarmRequest {
    CacheWarmRequest {
        model,
        context: TranscriptContext::default(),
        options,
    }
}

fn current() -> Arc<dyn Fn() -> bool + Send + Sync> {
    Arc::new(|| true)
}

async fn advance(millis: u64) {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    tokio::time::advance(Duration::from_millis(millis)).await;
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

fn reason(warmer: &CacheWarmer) -> Option<String> {
    warmer.status().reason
}

fn usage_entries(session: &SharedSession) -> usize {
    session
        .lock()
        .get_entries()
        .iter()
        .filter(|entry| entry["type"] == "usage")
        .count()
}

#[test]
fn derives_eligibility_and_timing_from_retention_and_provider_behavior() {
    let plain = SimpleStreamOptions::default();
    let mut long = SimpleStreamOptions::default();
    long.stream.cache_retention = Some(CacheRetention::Long);
    let mut none = SimpleStreamOptions::default();
    none.stream.cache_retention = Some(CacheRetention::None);
    let mut env_long = SimpleStreamOptions::default();
    env_long
        .stream
        .env
        .insert(pixy_identity::ENV_CACHE_RETENTION.into(), "long".into());
    assert_eq!(
        [
            get_prompt_cache_ttl_ms(&adaptive(), Some(&plain)),
            get_prompt_cache_ttl_ms(&adaptive(), Some(&long)),
            get_prompt_cache_ttl_ms(&adaptive(), Some(&none)),
            get_prompt_cache_ttl_ms(&adaptive(), Some(&env_long)),
            get_prompt_cache_ttl_ms(&openai(), Some(&long)),
            get_prompt_cache_ttl_ms(&unknown(), Some(&plain)),
        ],
        [
            Some(300_000.0),
            Some(3_600_000.0),
            None,
            Some(3_600_000.0),
            Some(86_400_000.0),
            None
        ]
    );
    assert_eq!(
        [
            get_cache_warming_delay_ms(300_000.0),
            get_cache_warming_delay_ms(60_000.0),
            get_cache_warming_delay_ms(10_000.0)
        ],
        [Some(270_000.0), Some(50_000.0), None]
    );
    let medium = SimpleStreamOptions {
        reasoning: Some(ThinkingLevel::Medium),
        ..Default::default()
    };
    assert_eq!(
        [
            is_cache_warming_replayable(&budget(), Some(&medium)),
            is_cache_warming_replayable(&budget(), Some(&plain)),
            is_cache_warming_replayable(&adaptive(), Some(&medium)),
            is_cache_warming_replayable(&openai(), Some(&medium)),
        ],
        [false, true, true, true]
    );
}

#[tokio::test(start_paused = true)]
async fn replays_profitable_requests_and_preserves_options_across_repeated_refreshes() {
    let fixture = fixture(Setup::default());
    let mut options = SimpleStreamOptions {
        reasoning: Some(ThinkingLevel::High),
        ..Default::default()
    };
    options.stream.session_id = Some("s".into());
    options.stream.signal = Some(tokio_util::sync::CancellationToken::new());
    let original_signal = options.stream.signal.clone().unwrap();

    fixture
        .warmer
        .start(request(adaptive(), options), current());
    advance(270_000).await;

    {
        let calls = fixture.calls.lock().unwrap();
        let (model, options) = &calls[0];
        assert_eq!(model.id, adaptive().id);
        assert_eq!(options.reasoning, Some(ThinkingLevel::High));
        assert_eq!(options.stream.session_id.as_deref(), Some("s"));
        assert_eq!(options.stream.max_tokens, Some(1));
        assert_eq!(options.stream.max_retries, 0);
        assert!(options.stream.disable_continuation);
        assert!(!options.stream.signal.as_ref().unwrap().is_cancelled());
        original_signal.cancel();
        assert!(!options.stream.signal.as_ref().unwrap().is_cancelled());
    }
    {
        let events = fixture.events.lock().unwrap();
        assert_eq!(events[0].continuation_probability, 1.0);
        assert_eq!(events[0].action, ExtensionAction::Warm);
        assert!((events[0].miss_cost - 0.575).abs() < 1e-6);
        assert!((events[0].warm_cost - 0.050025).abs() < 1e-6);
    }
    let usage: Vec<SessionEntry> = fixture
        .session
        .lock()
        .get_entries()
        .into_iter()
        .filter(|entry| entry["type"] == "usage")
        .collect();
    assert_eq!(usage.len(), 1);
    assert_eq!(usage[0]["kind"], "cache_warm");
    assert_eq!(usage[0]["provider"], adaptive().provider);
    assert_eq!(usage[0]["model"], adaptive().id);
    let expected: pixy_ai::types::Usage = serde_json::from_value(warm_usage()).unwrap();
    assert_eq!(usage[0]["usage"], serde_json::to_value(expected).unwrap());
    assert!(usage[0].get("note").is_none());
    {
        let warmed = fixture.warmed.lock().unwrap();
        assert_eq!(warmed.len(), 1);
        assert_eq!(warmed[0]["id"], usage[0]["id"]);
    }

    advance(270_000).await;
    assert_eq!(fixture.calls.lock().unwrap().len(), 2);
    fixture.warmer.cancel();
}

#[tokio::test(start_paused = true)]
async fn does_not_issue_refreshes_after_their_safe_deadline() {
    let fixture = fixture(Setup::default());
    fixture
        .warmer
        .start(request(adaptive(), Default::default()), current());

    fixture.offset.store(285_001, Ordering::SeqCst);
    advance(270_000).await;

    assert_eq!(fixture.calls.lock().unwrap().len(), 0);
    let status = fixture.warmer.status();
    assert_eq!(status.state, CacheWarmingState::Inactive);
    assert_eq!(
        status.reason.as_deref(),
        Some("cache refresh deadline missed")
    );
}

#[tokio::test(start_paused = true)]
async fn rechecks_the_deadline_after_an_extension_decision() {
    let offset_slot: Arc<Mutex<Option<Arc<AtomicI64>>>> = Arc::default();
    let slot = offset_slot.clone();
    let fixture = fixture(Setup {
        decide: Some(Arc::new(move |_event| {
            let slot = slot.clone();
            Box::pin(async move {
                tokio::task::yield_now().await;
                if let Some(offset) = slot.lock().unwrap().as_ref() {
                    offset.store(285_001, Ordering::SeqCst);
                }
                CacheWarmingAction::Warm
            })
        })),
        ..Default::default()
    });
    *offset_slot.lock().unwrap() = Some(fixture.offset.clone());
    fixture
        .warmer
        .start(request(adaptive(), Default::default()), current());

    advance(270_000).await;

    assert_eq!(fixture.calls.lock().unwrap().len(), 0);
    assert_eq!(
        reason(&fixture.warmer).as_deref(),
        Some("cache refresh deadline missed")
    );
}

#[tokio::test(start_paused = true)]
async fn applies_economic_decisions_and_extension_overrides() {
    let unprofitable = fixture(Setup {
        prompt_tokens: Some(5_000),
        ..Default::default()
    });
    unprofitable
        .warmer
        .start(request(adaptive(), Default::default()), current());
    advance(270_000).await;
    assert_eq!(unprofitable.calls.lock().unwrap().len(), 0);
    let status = unprofitable.warmer.status();
    assert_eq!(status.state, CacheWarmingState::Inactive);
    let decision = status.decision.expect("decision");
    assert_eq!(decision.action, CacheWarmingAction::Stop);
    assert!(decision.economics_available);
    assert_eq!(status.extension_override, Some(false));

    let forced = fixture(Setup {
        prompt_tokens: Some(5_000),
        decide: Some(Arc::new(|_| Box::pin(async { CacheWarmingAction::Warm }))),
        ..Default::default()
    });
    forced
        .warmer
        .start(request(adaptive(), Default::default()), current());
    advance(270_000).await;
    assert_eq!(forced.calls.lock().unwrap().len(), 1);
    let note = forced
        .session
        .lock()
        .get_entries()
        .iter()
        .find(|entry| entry["type"] == "usage")
        .map(|entry| entry["note"].clone());
    assert_eq!(note, Some(json!("extension override")));
    forced.warmer.cancel();

    let vetoed = fixture(Setup {
        decide: Some(Arc::new(|_| Box::pin(async { CacheWarmingAction::Stop }))),
        ..Default::default()
    });
    vetoed
        .warmer
        .start(request(adaptive(), Default::default()), current());
    advance(270_000).await;
    assert_eq!(vetoed.calls.lock().unwrap().len(), 0);
    let status = vetoed.warmer.status();
    assert_eq!(status.state, CacheWarmingState::Inactive);
    assert_eq!(status.extension_override, Some(true));

    let unavailable = fixture(Setup {
        prompt_tokens: Some(0),
        ..Default::default()
    });
    unavailable
        .warmer
        .start(request(adaptive(), Default::default()), current());
    let status = unavailable.warmer.status();
    assert_eq!(status.state, CacheWarmingState::Inactive);
    assert_eq!(
        status.reason.as_deref(),
        Some("cache economics unavailable")
    );
    advance(270_000).await;
    assert_eq!(unavailable.calls.lock().unwrap().len(), 0);
}

#[tokio::test(start_paused = true)]
async fn stops_for_unsupported_requests_context_changes_and_mode_changes() {
    let unsupported = fixture(Setup::default());
    *unsupported.mode.lock().unwrap() = "off".into();
    unsupported
        .warmer
        .start(request(adaptive(), Default::default()), current());
    assert_eq!(
        reason(&unsupported.warmer).as_deref(),
        Some("cache warming disabled")
    );
    *unsupported.mode.lock().unwrap() = "idle".into();
    unsupported
        .warmer
        .start(request(unknown(), Default::default()), current());
    assert_eq!(
        reason(&unsupported.warmer).as_deref(),
        Some("cache lifetime unavailable")
    );
    let high = SimpleStreamOptions {
        reasoning: Some(ThinkingLevel::High),
        ..Default::default()
    };
    unsupported.warmer.start(request(budget(), high), current());
    assert_eq!(
        reason(&unsupported.warmer).as_deref(),
        Some("request cannot be replayed safely")
    );

    let still_current = Arc::new(Mutex::new(true));
    let flag = still_current.clone();
    unsupported.warmer.start(
        request(adaptive(), Default::default()),
        Arc::new(move || *flag.lock().unwrap()),
    );
    *still_current.lock().unwrap() = false;
    assert_eq!(
        reason(&unsupported.warmer).as_deref(),
        Some("conversation context changed")
    );
    advance(270_000).await;
    assert_eq!(unsupported.calls.lock().unwrap().len(), 0);

    unsupported
        .warmer
        .start(request(adaptive(), Default::default()), current());
    *unsupported.mode.lock().unwrap() = "off".into();
    advance(270_000).await;
    assert_eq!(unsupported.calls.lock().unwrap().len(), 0);

    let streaming = fixture(Setup {
        mode: Some("streaming"),
        prompt_tokens: Some(400_000),
        ..Default::default()
    });
    streaming
        .warmer
        .start(request(adaptive(), Default::default()), current());
    streaming.warmer.on_agent_settled();
    assert_eq!(
        reason(&streaming.warmer).as_deref(),
        Some("agent run settled")
    );
}

#[tokio::test(start_paused = true)]
async fn aborts_replaced_requests_and_does_not_record_failed_refreshes() {
    let release: Arc<Mutex<Option<oneshot::Sender<()>>>> = Arc::default();
    let slot = release.clone();
    let pending = fixture(Setup {
        result: Some(Arc::new(move |model: Arc<Model>| {
            let (sender, receiver) = oneshot::channel();
            *slot.lock().unwrap() = Some(sender);
            Box::pin(async move {
                let _ = receiver.await;
                response(&model, "length")
            })
        })),
        ..Default::default()
    });
    pending
        .warmer
        .start(request(adaptive(), Default::default()), current());
    advance(270_000).await;
    let signal = pending.calls.lock().unwrap()[0]
        .1
        .stream
        .signal
        .clone()
        .unwrap();
    pending
        .warmer
        .start(request(adaptive(), Default::default()), current());
    assert!(signal.is_cancelled());
    if let Some(sender) = release.lock().unwrap().take() {
        let _ = sender.send(());
    }
    pending.warmer.cancel();
    advance(600_000).await;
    assert_eq!(pending.calls.lock().unwrap().len(), 1);
    assert_eq!(usage_entries(&pending.session), 0);

    let failed = fixture(Setup {
        result: Some(Arc::new(|model: Arc<Model>| {
            Box::pin(async move { response(&model, "error") })
        })),
        ..Default::default()
    });
    failed
        .warmer
        .start(request(adaptive(), Default::default()), current());
    advance(270_000).await;
    assert_eq!(usage_entries(&failed.session), 0);
    failed.warmer.cancel();
}

#[test]
fn formats_status_and_usage_entries() {
    let decision = CacheWarmingDecision {
        phase: CacheWarmingPhase::Idle,
        warm_cost: 0.013,
        miss_cost: 0.621,
        continuation_probability: 0.6,
        expected_savings: 0.36,
        economics_available: true,
        action: CacheWarmingAction::Warm,
    };
    let status = CacheWarmingStatus {
        state: CacheWarmingState::Scheduled,
        reason: None,
        next_warm_at: Some(222_000.0),
        decision: Some(decision),
        extension_override: None,
    };
    assert_eq!(
        format_cache_warming_status(&status, 0.0),
        "Decision in 3m 42s (60% continuation probability, expected savings $0.360 >= $0.050 -> warm)"
    );
    let usage = json!({
        "input": 0, "output": 1, "cacheRead": 100, "cacheWrite": 0, "totalTokens": 101,
        "cost": {"input": 0.00004, "output": 0.00005, "cacheRead": 0.02940725, "cacheWrite": 0, "total": 0.02949725},
    });
    let usage: pixy_ai::types::Usage = serde_json::from_value(usage).unwrap();
    let dir = TempDir::new().unwrap();
    let mut manager = SessionManager::in_memory(
        &environment(dir.path(), []),
        NewSessionOptions::default(),
        Vec::new(),
    )
    .unwrap();
    let entry = pixy_core::core::session_manager::SessionStorage::append_usage(
        &mut manager,
        "cache_warm",
        &adaptive().provider,
        &adaptive().id,
        &usage,
        Some("extension override"),
    )
    .unwrap();
    assert_eq!(
        format_cache_warming_usage(
            entry["usage"]["cost"]["total"].as_f64().unwrap(),
            entry["note"].as_str()
        ),
        "Cache warmed (extension override): $0.029497"
    );
    let _: Option<AgentMessage> = None;
}

#[tokio::test]
async fn emit_cache_warming_decision_uses_the_last_extension_override() {
    use pixy_core::core::extensions::CacheWarmingDecisionEventResult;

    use crate::session_support::{HarnessOptions, create_harness, factory};

    let harness = create_harness(HarnessOptions {
        extension_factories: vec![
            factory(|api| {
                api.on_sync::<CacheWarmingDecisionEvent>(|_event, _ctx| {
                    Ok(Some(CacheWarmingDecisionEventResult {
                        action: Some(ExtensionAction::Warm),
                    }))
                })?;
                Ok(())
            }),
            factory(|api| {
                api.on_sync::<CacheWarmingDecisionEvent>(|_event, _ctx| {
                    Ok(Some(CacheWarmingDecisionEventResult {
                        action: Some(ExtensionAction::Stop),
                    }))
                })?;
                Ok(())
            }),
        ],
        ..Default::default()
    })
    .await;
    let event = CacheWarmingDecisionEvent {
        warm_cost: 0.05,
        miss_cost: 0.5,
        continuation_probability: 0.15,
        action: ExtensionAction::Warm,
    };

    let action = harness
        .session
        .extension_runner()
        .emit_cache_warming_decision(event)
        .await;

    assert_eq!(to_extension(from_extension(action)), ExtensionAction::Stop);
}

struct DropSignal(Arc<tokio::sync::Notify>);

impl Drop for DropSignal {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

#[tokio::test(start_paused = true)]
async fn drops_a_pending_extension_decision_when_the_warmer_is_cancelled() {
    let dropped = Arc::new(tokio::sync::Notify::new());
    let started = Arc::new(tokio::sync::Notify::new());
    let (seen, entered) = (dropped.clone(), started.clone());
    let fixture = fixture(Setup {
        decide: Some(Arc::new(move |_event| {
            let signal = DropSignal(seen.clone());
            let entered = entered.clone();
            Box::pin(async move {
                let _signal = signal;
                entered.notify_one();
                futures::future::pending::<CacheWarmingAction>().await
            })
        })),
        ..Default::default()
    });
    fixture
        .warmer
        .start(request(adaptive(), Default::default()), current());
    advance(270_000).await;
    tokio::time::timeout(Duration::from_secs(1), started.notified())
        .await
        .expect("the extension decision started");

    fixture.warmer.cancel();

    tokio::time::timeout(Duration::from_secs(1), dropped.notified())
        .await
        .expect("the pending extension decision was dropped");
}
