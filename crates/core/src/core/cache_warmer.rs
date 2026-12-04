use std::{sync::Arc, time::Duration};

use futures::future::BoxFuture;
use parking_lot::Mutex;
use pixy_agent::StreamFn;
use pixy_ai::{
    cache_warming::{
        CACHE_WARMING_MAX_AGE_MS, CACHE_WARMING_MAX_IDLE_AGE_MS,
        CACHE_WARMING_MINIMUM_EXPECTED_SAVINGS, CacheWarmingAction, CacheWarmingDecision,
        CacheWarmingPhase, evaluate_cache_warming, get_cache_warming_delay_ms,
        get_cache_warming_request_options, get_prompt_cache_ttl_ms, is_cache_warming_replayable,
    },
    types::{Model, SimpleStreamOptions, StopReason, TranscriptContext},
};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::{
    extensions::CacheWarmingDecisionEvent,
    session_manager::{SessionEntry, SharedSession},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CacheWarmingState {
    Inactive,
    Scheduled,
    Refreshing,
}

#[derive(Clone, Debug)]
pub struct CacheWarmingStatus {
    pub state: CacheWarmingState,
    pub reason: Option<String>,
    pub next_warm_at: Option<f64>,
    pub decision: Option<CacheWarmingDecision>,
    pub extension_override: Option<bool>,
}

impl CacheWarmingStatus {
    fn inactive(reason: &str) -> Self {
        Self {
            state: CacheWarmingState::Inactive,
            reason: Some(reason.to_owned()),
            next_warm_at: None,
            decision: None,
            extension_override: None,
        }
    }
}

#[derive(Clone)]
pub struct CacheWarmRequest {
    pub model: Arc<Model>,
    pub context: TranscriptContext,
    pub options: SimpleStreamOptions,
}

pub type CacheWarmDecide =
    Arc<dyn Fn(CacheWarmingDecisionEvent) -> BoxFuture<'static, CacheWarmingAction> + Send + Sync>;
pub type CacheWarmClock = Arc<dyn Fn() -> f64 + Send + Sync>;
pub type CacheWarmedListener = Arc<dyn Fn(SessionEntry) + Send + Sync>;

struct ActiveRun {
    id: u64,
    request: CacheWarmRequest,
    is_current: Arc<dyn Fn() -> bool + Send + Sync>,
    ttl_ms: f64,
    delay_ms: f64,
    refresh_deadline_at: f64,
    started_at: f64,
    controller: CancellationToken,
    phase: CacheWarmingPhase,
    next_warm_at: f64,
    extension_override: bool,
    timer: Option<JoinHandle<()>>,
}

struct State {
    run: Option<ActiveRun>,
    inactive: CacheWarmingStatus,
    next_id: u64,
}

struct Inner {
    stream: StreamFn,
    session: SharedSession,
    get_mode: Arc<dyn Fn() -> String + Send + Sync>,
    decide: CacheWarmDecide,
    clock: CacheWarmClock,
    state: Mutex<State>,
    on_warmed: Mutex<Option<CacheWarmedListener>>,
}

/// Keeps one prompt cache entry alive by re-sending its request with a one-token output cap
/// before the entry expires. `start` replaces any previous run; warm requests never extend the
/// fixed safety windows.
#[derive(Clone)]
pub struct CacheWarmer {
    inner: Arc<Inner>,
}

pub fn system_clock() -> CacheWarmClock {
    Arc::new(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |elapsed| elapsed.as_millis() as f64)
    })
}

fn last_prompt_tokens(entries: &[SessionEntry]) -> i64 {
    entries
        .iter()
        .rev()
        .find(|entry| entry["type"] == "message" && entry["message"]["role"] == "assistant")
        .map_or(0, |entry| {
            let usage = &entry["message"]["usage"];
            ["input", "cacheRead", "cacheWrite"]
                .iter()
                .map(|key| usage[*key].as_i64().unwrap_or(0))
                .sum()
        })
}

impl CacheWarmer {
    pub fn new(
        stream: StreamFn,
        session: SharedSession,
        get_mode: Arc<dyn Fn() -> String + Send + Sync>,
        decide: Option<CacheWarmDecide>,
        clock: Option<CacheWarmClock>,
    ) -> Self {
        let decide = decide.unwrap_or_else(|| {
            Arc::new(|event: CacheWarmingDecisionEvent| {
                let action = match event.action {
                    crate::core::extensions::CacheWarmingAction::Warm => CacheWarmingAction::Warm,
                    crate::core::extensions::CacheWarmingAction::Stop => CacheWarmingAction::Stop,
                };
                Box::pin(async move { action })
            })
        });
        Self {
            inner: Arc::new(Inner {
                stream,
                session,
                get_mode,
                decide,
                clock: clock.unwrap_or_else(system_clock),
                state: Mutex::new(State {
                    run: None,
                    inactive: CacheWarmingStatus::inactive("waiting for first request"),
                    next_id: 0,
                }),
                on_warmed: Mutex::new(None),
            }),
        }
    }

    pub fn set_on_warmed(&self, listener: Option<CacheWarmedListener>) {
        *self.inner.on_warmed.lock() = listener;
    }

    pub fn status(&self) -> CacheWarmingStatus {
        let inner = &self.inner;
        if (inner.get_mode)() == "off" {
            return CacheWarmingStatus::inactive("cache warming disabled");
        }
        let state = inner.state.lock();
        let Some(run) = &state.run else {
            return state.inactive.clone();
        };
        if !(run.is_current)() {
            return CacheWarmingStatus::inactive("conversation context changed");
        }
        let decision = inner.evaluate(run);
        let refreshing = run.timer.is_none();
        if !decision.economics_available && !refreshing {
            return CacheWarmingStatus::inactive("cache economics unavailable");
        }
        CacheWarmingStatus {
            state: if refreshing {
                CacheWarmingState::Refreshing
            } else {
                CacheWarmingState::Scheduled
            },
            reason: None,
            next_warm_at: Some(run.next_warm_at),
            decision: Some(decision),
            extension_override: Some(run.extension_override),
        }
    }

    /// Keep the prompt cache entry written by `request` warm while `is_current` holds.
    pub fn start(
        &self,
        request: CacheWarmRequest,
        is_current: Arc<dyn Fn() -> bool + Send + Sync>,
    ) {
        let ttl_ms = get_prompt_cache_ttl_ms(&request.model, Some(&request.options));
        self.start_with_ttl(request, is_current, ttl_ms);
    }

    pub(super) fn start_with_ttl(
        &self,
        request: CacheWarmRequest,
        is_current: Arc<dyn Fn() -> bool + Send + Sync>,
        ttl_ms: Option<f64>,
    ) {
        let inner = &self.inner;
        inner.clear_run();
        if (inner.get_mode)() == "off" {
            inner.stop("cache warming disabled", None);
            return;
        }
        if !is_cache_warming_replayable(&request.model, Some(&request.options)) {
            inner.stop("request cannot be replayed safely", None);
            return;
        }
        let Some(ttl_ms) = ttl_ms else {
            let none = request.options.stream.cache_retention
                == Some(pixy_ai::types::CacheRetention::None);
            inner.stop(
                if none {
                    "request disabled prompt caching"
                } else {
                    "cache lifetime unavailable"
                },
                None,
            );
            return;
        };
        let Some(delay_ms) = get_cache_warming_delay_ms(ttl_ms) else {
            inner.stop("cache lifetime unavailable", None);
            return;
        };
        let id = {
            let mut state = inner.state.lock();
            state.next_id += 1;
            let id = state.next_id;
            state.run = Some(ActiveRun {
                id,
                request,
                is_current,
                ttl_ms,
                delay_ms,
                refresh_deadline_at: 0.0,
                started_at: (inner.clock)(),
                controller: CancellationToken::new(),
                phase: CacheWarmingPhase::Streaming,
                next_warm_at: 0.0,
                extension_override: false,
                timer: None,
            });
            id
        };
        Inner::schedule(inner, id);
    }

    pub fn on_agent_settled(&self) {
        let inner = &self.inner;
        let reason = {
            let mut state = inner.state.lock();
            let Some(run) = state.run.as_mut() else {
                return;
            };
            if (inner.get_mode)() == "streaming" {
                Some("agent run settled")
            } else {
                run.phase = CacheWarmingPhase::Idle;
                let deadline = run.started_at + CACHE_WARMING_MAX_IDLE_AGE_MS as f64;
                (run.next_warm_at > deadline || (inner.clock)() >= deadline)
                    .then_some("30-minute idle safety limit reached")
            }
        };
        if let Some(reason) = reason {
            inner.stop(reason, None);
        }
    }

    /// Reconcile an active run after the persisted warming mode changes.
    pub fn on_mode_changed(&self) {
        let reason = {
            let state = self.inner.state.lock();
            state
                .run
                .as_ref()
                .and_then(|run| self.inner.mode_stop_reason(run))
        };
        if let Some(reason) = reason {
            self.inner.stop(reason, None);
        }
    }

    pub fn cancel(&self) {
        self.inner.stop("inactive", None);
    }
}

impl Inner {
    fn clear_run(&self) {
        let run = self.state.lock().run.take();
        if let Some(run) = run {
            if let Some(timer) = &run.timer {
                timer.abort();
            }
            run.controller.cancel();
        }
    }

    fn stop(&self, reason: &str, stopped: Option<(CacheWarmingDecision, bool)>) {
        self.clear_run();
        let mut status = CacheWarmingStatus::inactive(reason);
        if let Some((decision, extension_override)) = stopped {
            status.decision = Some(decision);
            status.extension_override = Some(extension_override);
        }
        self.state.lock().inactive = status;
    }

    fn mode_stop_reason(&self, run: &ActiveRun) -> Option<&'static str> {
        match (self.get_mode)().as_str() {
            "off" => Some("cache warming disabled"),
            "streaming" if run.phase == CacheWarmingPhase::Idle => Some("agent run settled"),
            _ => None,
        }
    }

    fn evaluate(&self, run: &ActiveRun) -> CacheWarmingDecision {
        let branch = self.session.lock().get_branch(None);
        evaluate_cache_warming(&run.request.model, last_prompt_tokens(&branch), run.phase)
    }

    fn schedule(this: &Arc<Self>, id: u64) {
        let now = (this.clock)();
        let outcome = {
            let mut state = this.state.lock();
            let Some(run) = state.run.as_mut().filter(|run| run.id == id) else {
                return;
            };
            run.extension_override = false;
            run.next_warm_at = now + run.delay_ms;
            run.refresh_deadline_at =
                run.next_warm_at + ((run.ttl_ms - run.delay_ms) / 2.0).floor();
            let deadline = run.started_at
                + if run.phase == CacheWarmingPhase::Idle {
                    CACHE_WARMING_MAX_IDLE_AGE_MS
                } else {
                    CACHE_WARMING_MAX_AGE_MS
                } as f64;
            if run.next_warm_at > deadline || now >= deadline {
                Err(if run.phase == CacheWarmingPhase::Idle {
                    "30-minute idle safety limit reached"
                } else {
                    "one-hour safety limit reached"
                })
            } else {
                Ok((run.next_warm_at - now).max(0.0))
            }
        };
        match outcome {
            Err(reason) => this.stop(reason, None),
            Ok(wait_ms) => {
                let inner = this.clone();
                let handle = tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(wait_ms as u64)).await;
                    Inner::refresh(&inner, id).await;
                });
                let mut state = this.state.lock();
                match state.run.as_mut().filter(|run| run.id == id) {
                    Some(run) => run.timer = Some(handle),
                    None => handle.abort(),
                }
            }
        }
    }

    fn validate(&self, id: u64) -> bool {
        let reason = {
            let state = self.state.lock();
            let Some(run) = state.run.as_ref().filter(|run| run.id == id) else {
                return false;
            };
            match self.mode_stop_reason(run) {
                Some(reason) => Some(reason),
                None if !(run.is_current)() => Some("conversation context changed"),
                None => None,
            }
        };
        match reason {
            None => true,
            Some(reason) => {
                self.stop(reason, None);
                false
            }
        }
    }

    fn deadline_missed(&self, id: u64) -> bool {
        let missed = {
            let state = self.state.lock();
            state
                .run
                .as_ref()
                .filter(|run| run.id == id)
                .is_some_and(|run| (self.clock)() > run.refresh_deadline_at)
        };
        if missed {
            self.stop("cache refresh deadline missed", None);
        }
        missed
    }

    async fn refresh(this: &Arc<Self>, id: u64) {
        {
            let mut state = this.state.lock();
            if let Some(run) = state.run.as_mut().filter(|run| run.id == id) {
                run.timer = None;
            }
        }
        if !this.validate(id) || this.deadline_missed(id) {
            return;
        }
        let decision = {
            let state = this.state.lock();
            let Some(run) = state.run.as_ref().filter(|run| run.id == id) else {
                return;
            };
            this.evaluate(run)
        };
        let event = CacheWarmingDecisionEvent {
            warm_cost: decision.warm_cost,
            miss_cost: decision.miss_cost,
            continuation_probability: decision.continuation_probability,
            action: match decision.action {
                CacheWarmingAction::Warm => crate::core::extensions::CacheWarmingAction::Warm,
                CacheWarmingAction::Stop => crate::core::extensions::CacheWarmingAction::Stop,
            },
        };
        let controller = {
            let state = this.state.lock();
            let Some(run) = state.run.as_ref().filter(|run| run.id == id) else {
                return;
            };
            run.controller.clone()
        };
        let action = tokio::select! {
            biased;
            () = controller.cancelled() => return,
            action = (this.decide)(event) => action,
        };
        if !this.validate(id) || this.deadline_missed(id) {
            return;
        }
        let extension_override = action != decision.action;
        if action == CacheWarmingAction::Stop {
            let reason = if extension_override {
                "stopped by extension"
            } else if decision.economics_available {
                "expected savings below threshold"
            } else {
                "cache economics unavailable"
            };
            this.stop(reason, Some((decision, extension_override)));
            return;
        }
        let request = {
            let mut state = this.state.lock();
            let Some(run) = state.run.as_mut().filter(|run| run.id == id) else {
                return;
            };
            run.extension_override = extension_override;
            (
                run.request.clone(),
                get_cache_warming_request_options(&run.request.options, run.controller.clone()),
            )
        };
        let (request, options) = request;
        let message = tokio::select! {
            biased;
            () = controller.cancelled() => return,
            message = async {
                let streamed =
                    (this.stream)(request.model.clone(), request.context.clone(), options).await;
                match streamed {
                    Ok(stream) => stream
                        .result()
                        .await
                        .ok()
                        .map(|message| message.read(Clone::clone)),
                    Err(_) => None,
                }
            } => message,
        };
        if !this.validate(id) {
            return;
        }
        if let Some(message) = message
            && !matches!(message.stop_reason, StopReason::Error | StopReason::Aborted)
        {
            let model = message
                .response_model
                .clone()
                .unwrap_or_else(|| message.model.clone());
            let note = extension_override.then_some("extension override");
            let entry = this.session.lock().append_usage(
                "cache_warm",
                &message.provider,
                &model,
                &message.usage,
                note,
            );
            if let Ok(entry) = entry {
                let listener = this.on_warmed.lock().clone();
                if let Some(listener) = listener {
                    listener(entry);
                }
            }
        }
        let current = this
            .state
            .lock()
            .run
            .as_ref()
            .is_some_and(|run| run.id == id);
        if current {
            Inner::schedule(this, id);
        }
    }
}

fn format_dollars(value: f64) -> String {
    if value < 0.0 {
        format!("-${:.3}", value.abs())
    } else {
        format!("${value:.3}")
    }
}

fn format_economics(decision: &CacheWarmingDecision) -> String {
    if !decision.economics_available {
        return "cache economics unavailable".to_owned();
    }
    let probability = (decision.continuation_probability * 100.0).round();
    let probability_text = if decision.phase == CacheWarmingPhase::Streaming {
        format!("{probability}% continuation probability while agent is running")
    } else {
        format!("{probability}% continuation probability")
    };
    let comparison = if decision.action == CacheWarmingAction::Warm {
        ">="
    } else {
        "<"
    };
    format!(
        "{probability_text}, expected savings {} {comparison} ${:.3}",
        format_dollars(decision.expected_savings),
        CACHE_WARMING_MINIMUM_EXPECTED_SAVINGS
    )
}

fn format_decision_time(next_warm_at: Option<f64>, now: f64) -> String {
    let Some(next) = next_warm_at.filter(|next| *next > now) else {
        return "Decision now".to_owned();
    };
    let mut remaining = ((next - now) / 1000.0).ceil() as u64;
    let hours = remaining / 3600;
    remaining %= 3600;
    let minutes = remaining / 60;
    let seconds = remaining % 60;
    let mut parts = Vec::new();
    if hours > 0 {
        parts.push(format!("{hours}h"));
    }
    if minutes > 0 {
        parts.push(format!("{minutes}m"));
    }
    if seconds > 0 || parts.is_empty() {
        parts.push(format!("{seconds}s"));
    }
    format!("Decision in {}", parts.join(" "))
}

/// One-line status for `/session`.
pub fn format_cache_warming_status(status: &CacheWarmingStatus, now: f64) -> String {
    let Some(decision) = status.decision.as_ref().filter(|decision| {
        !(status.state == CacheWarmingState::Inactive
            && !decision.economics_available
            && status.extension_override != Some(true))
    }) else {
        return format!(
            "Inactive ({})",
            status.reason.as_deref().unwrap_or("unknown reason")
        );
    };
    let details = if status.extension_override == Some(true) {
        format!("extension override, {}", format_economics(decision))
    } else {
        let action = match decision.action {
            CacheWarmingAction::Warm => "warm",
            CacheWarmingAction::Stop => "stop",
        };
        format!("{} -> {action}", format_economics(decision))
    };
    match status.state {
        CacheWarmingState::Inactive => format!("Stopped ({details})"),
        CacheWarmingState::Refreshing => format!("Warming cache ({details})"),
        CacheWarmingState::Scheduled => {
            format!(
                "{} ({details})",
                format_decision_time(status.next_warm_at, now)
            )
        }
    }
}

/// One-line transcript text for the total cost of one or more consecutive cache warms.
pub fn format_cache_warming_usage(total_cost: f64, note: Option<&str>) -> String {
    let note_text = note
        .filter(|note| !note.is_empty())
        .map(|note| format!(" ({note})"))
        .unwrap_or_default();
    let fixed = format!("{total_cost:.6}");
    let trimmed = match fixed.split_once('.') {
        Some((whole, fraction)) => {
            let kept = fraction.trim_end_matches('0');
            let kept = if kept.len() < 3 { &fraction[..3] } else { kept };
            format!("{whole}.{kept}")
        }
        None => fixed,
    };
    format!("Cache warmed{note_text}: ${trimmed}")
}
