use std::sync::{Arc, Weak};

use futures::future::BoxFuture;
use pixy_agent::types::AgentMessage;
use pixy_ai::{
    auth::resolve::AuthResolutionOverrides,
    types::{
        AssistantMessage, Message, Model, ProviderEnv, ProviderHeaders, RequestAuthErrorKind,
        StopReason, StreamErrorInfo, ThinkingLevel, Usage,
    },
    utils::{
        overflow::{is_context_overflow, is_recoverable_length},
        retry::{RetryCallbacks, RetryPolicy, retry_assistant_call},
    },
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::core::{
    compaction::{
        AssistantRetry, CompactionError, CompactionPreparation, CompactionResult,
        CompactionSettings, SummarizationOptions, calculate_context_tokens, compact,
        estimate_context_tokens, estimate_projected_context_tokens, estimate_tokens,
        prepare_compaction, should_compact,
    },
    extensions::{
        CompactionReason, ModelRouteReason, SessionBeforeCompactEvent, SessionCompactEvent,
        SessionCompactFailedEvent,
    },
    messages::timestamp_ms,
    model_runtime::{ResolveModelOptions, resolve_shared},
    session_manager::{
        SessionEntry, SessionProjection, SummaryMetadata, get_latest_compaction_entry,
    },
    virtual_models::is_virtual_model,
};

use super::{
    convert::to_core,
    session::{AgentSession, Inner, ReservationGuard},
    types::{AgentSessionEvent, CompactionEventReason, SummarizationSource},
};

pub type AutoCompactionRunner<'a> =
    dyn Fn(CompactionEventReason, bool) -> BoxFuture<'a, bool> + Send + Sync + 'a;

const OVERFLOW_RECOVERY_FAILED: &str = "Context overflow recovery failed after one compact-and-retry attempt. Try reducing context or switching to a larger-context model.";
const TRUNCATED_RECOVERY_FAILED: &str =
    "Truncated response recovery failed after one compact-and-retry attempt.";

fn extension_reason(reason: CompactionEventReason) -> CompactionReason {
    match reason {
        CompactionEventReason::Manual => CompactionReason::Manual,
        CompactionEventReason::Threshold => CompactionReason::Threshold,
        CompactionEventReason::Overflow => CompactionReason::Overflow,
    }
}

fn preparation_value(preparation: &CompactionPreparation) -> Value {
    let messages = |messages: &[crate::core::messages::AgentMessage]| -> Vec<Value> {
        messages.iter().map(|message| (**message).clone()).collect()
    };
    json!({
        "firstKeptEntryId": preparation.first_kept_entry_id,
        "messagesToSummarize": messages(&preparation.messages_to_summarize),
        "turnPrefixMessages": messages(&preparation.turn_prefix_messages),
        "isSplitTurn": preparation.is_split_turn,
        "tokensBefore": preparation.tokens_before,
        "previousSummary": preparation.previous_summary,
        "fileOps": {
            "read": preparation.file_ops.read.iter().collect::<Vec<_>>(),
            "written": preparation.file_ops.written.iter().collect::<Vec<_>>(),
            "edited": preparation.file_ops.edited.iter().collect::<Vec<_>>(),
        },
        "settings": {
            "enabled": preparation.settings.enabled,
            "reserveTokens": preparation.settings.reserve_tokens,
            "keepRecentTokens": preparation.settings.keep_recent_tokens,
        },
    })
}

struct SessionSummarizationRetry {
    policy: RetryPolicy,
    callbacks: RetryCallbacks,
}

impl AssistantRetry for SessionSummarizationRetry {
    fn call<'a>(
        &'a self,
        produce: &'a (
                dyn Fn() -> BoxFuture<'a, Result<AssistantMessage, pixy_ai::types::StreamError>>
                    + Send
                    + Sync
            ),
        signal: Option<&'a CancellationToken>,
    ) -> BoxFuture<'a, Result<AssistantMessage, pixy_ai::types::StreamError>> {
        Box::pin(retry_assistant_call(
            produce,
            Some(&self.policy),
            signal,
            &self.callbacks,
        ))
    }
}

pub(super) struct SummarizationRequest {
    pub model: Arc<Model>,
    pub api_key: Option<String>,
    pub headers: ProviderHeaders,
    pub env: ProviderEnv,
    pub thinking_level: ThinkingLevel,
}

pub(super) enum CompactionFailure {
    Cancelled,
    Failed(String),
}

impl CompactionFailure {
    pub(super) fn message(&self) -> String {
        match self {
            Self::Cancelled => "Compaction cancelled".to_owned(),
            Self::Failed(message) => message.clone(),
        }
    }
}

struct PreparedCompaction {
    summary: String,
    first_kept_entry_id: Option<String>,
    tokens_before: i64,
    usage: Option<Usage>,
    details: Option<Value>,
    from_extension: bool,
}

struct CompactionRun {
    reason: CompactionEventReason,
    will_retry: bool,
    custom_instructions: Option<String>,
    cancel: CancellationToken,
    registration: Arc<CancellationToken>,
    started: bool,
    from_extension: bool,
    cancelled_by_extension: bool,
}

impl CompactionRun {
    fn new(
        reason: CompactionEventReason,
        will_retry: bool,
        custom_instructions: Option<String>,
        cancel: CancellationToken,
    ) -> Self {
        Self {
            reason,
            will_retry,
            custom_instructions,
            registration: Arc::new(cancel.clone()),
            cancel,
            started: false,
            from_extension: false,
            cancelled_by_extension: false,
        }
    }

    fn aborted(&self, failure: &CompactionFailure) -> bool {
        self.cancel.is_cancelled()
            || self.cancelled_by_extension
            || matches!(failure, CompactionFailure::Cancelled)
    }
}

impl AgentSession {
    pub fn abort_compaction(&self) {
        let (manual, auto) = {
            let state = self.inner.state.lock();
            (
                state.manual_compaction_cancel.clone(),
                state.auto_compaction_cancel.clone(),
            )
        };
        for cancel in [manual, auto].into_iter().flatten() {
            cancel.cancel();
        }
    }

    pub async fn compact(
        &self,
        custom_instructions: Option<&str>,
    ) -> Result<CompactionResult, String> {
        self.abort().await;
        let inner = &self.inner;
        let mut run = CompactionRun::new(
            CompactionEventReason::Manual,
            false,
            custom_instructions.map(str::to_owned),
            CancellationToken::new(),
        );
        inner.state.lock().manual_compaction_cancel = Some(run.registration.clone());
        let _reservation =
            ReservationGuard::new(inner, run.registration.clone(), |state, token| {
                if state
                    .manual_compaction_cancel
                    .as_ref()
                    .is_some_and(|slot| Arc::ptr_eq(slot, token))
                {
                    state.manual_compaction_cancel = None;
                }
            });
        inner.emit(AgentSessionEvent::CompactionStart {
            reason: CompactionEventReason::Manual,
        });
        match inner.run_manual_compaction(&mut run).await {
            Ok(result) => {
                inner.clear_manual_compaction_state();
                inner.emit(AgentSessionEvent::CompactionEnd {
                    reason: CompactionEventReason::Manual,
                    result: Some(result.clone()),
                    aborted: false,
                    will_retry: false,
                    error_message: None,
                });
                Ok(result)
            }
            Err(failure) => {
                let message = failure.message();
                let aborted = run.aborted(&failure);
                let error_message = (!aborted).then(|| format!("Compaction failed: {message}"));
                inner.clear_manual_compaction_state();
                inner.emit(AgentSessionEvent::CompactionEnd {
                    reason: CompactionEventReason::Manual,
                    result: None,
                    aborted,
                    will_retry: false,
                    error_message: error_message.clone(),
                });
                inner
                    .emit_session_compact_failed(
                        CompactionEventReason::Manual,
                        error_message,
                        aborted,
                        false,
                        run.from_extension,
                    )
                    .await;
                Err(message)
            }
        }
    }

    #[doc(hidden)]
    pub async fn check_compaction(
        &self,
        message: &AssistantMessage,
        skip_aborted_check: bool,
    ) -> bool {
        self.inner
            .check_compaction(&Arc::new(message.clone()), skip_aborted_check)
            .await
    }

    #[doc(hidden)]
    pub async fn check_compaction_with(
        &self,
        message: &AssistantMessage,
        skip_aborted_check: bool,
        run: &AutoCompactionRunner<'_>,
    ) -> bool {
        self.inner
            .check_compaction_with(&Arc::new(message.clone()), skip_aborted_check, run)
            .await
    }

    #[doc(hidden)]
    pub async fn run_auto_compaction(
        &self,
        reason: CompactionEventReason,
        will_retry: bool,
    ) -> bool {
        self.inner.run_auto_compaction(reason, will_retry).await
    }
}

impl Inner {
    fn compaction_settings(&self, model: Option<&Model>) -> Result<CompactionSettings, String> {
        let settings = self
            .settings
            .lock()
            .get_compaction_settings(model)
            .map_err(|error| error.to_string())?;
        Ok(CompactionSettings {
            enabled: settings.enabled,
            reserve_tokens: settings.reserve_tokens as i64,
            keep_recent_tokens: settings.keep_recent_tokens as i64,
        })
    }

    pub(super) fn clear_manual_compaction_state(&self) {
        self.state.lock().manual_compaction_cancel = None;
        self.resolve_idle_wait_if_idle();
    }

    async fn emit_session_compact_failed(
        &self,
        reason: CompactionEventReason,
        error_message: Option<String>,
        aborted: bool,
        will_retry: bool,
        from_extension: bool,
    ) {
        if self.runner().has_handlers::<SessionCompactFailedEvent>() {
            self.runner()
                .emit(SessionCompactFailedEvent {
                    reason: extension_reason(reason),
                    error_message,
                    aborted,
                    will_retry,
                    from_extension,
                })
                .await;
        }
    }

    pub(super) fn summarization_retry(
        self: &Arc<Self>,
        source: SummarizationSource,
    ) -> Arc<dyn AssistantRetry> {
        let retry_settings = self.settings.lock().get_retry_settings();
        Arc::new(SessionSummarizationRetry {
            policy: RetryPolicy {
                enabled: retry_settings.enabled,
                max_retries: retry_settings.max_retries,
                base_delay_ms: retry_settings.base_delay_ms,
                max_agent_delay_ms: Some(retry_settings.max_agent_delay_ms),
            },
            callbacks: self.summarization_retry_callbacks(source),
        })
    }

    fn summarization_retry_callbacks(
        self: &Arc<Self>,
        source: SummarizationSource,
    ) -> RetryCallbacks {
        let scheduled: Weak<Inner> = Arc::downgrade(self);
        let started = scheduled.clone();
        let finished = scheduled.clone();
        RetryCallbacks {
            on_retry_scheduled: Some(Arc::new(move |attempt, max_attempts, delay_ms, message| {
                if let Some(inner) = scheduled.upgrade() {
                    inner.emit(AgentSessionEvent::SummarizationRetryScheduled {
                        attempt,
                        max_attempts,
                        delay_ms,
                        error_message: message.to_owned(),
                    });
                }
            })),
            on_retry_attempt_start: Some(Arc::new(move || {
                if let Some(inner) = started.upgrade() {
                    inner.emit(AgentSessionEvent::SummarizationRetryAttemptStart { source });
                }
            })),
            on_retry_finished: Some(Arc::new(move |_, _, _| {
                if let Some(inner) = finished.upgrade() {
                    inner.emit(AgentSessionEvent::SummarizationRetryFinished);
                }
            })),
        }
    }

    pub(super) async fn summarization_request(
        &self,
        model: &Arc<Model>,
        signal: &CancellationToken,
    ) -> Result<SummarizationRequest, CompactionFailure> {
        let state = self.agent.state();
        let (model, thinking_level) = if is_virtual_model(&model.api) {
            let messages: Vec<crate::core::messages::AgentMessage> =
                state.messages.iter().map(super::convert::to_core).collect();
            let route = resolve_shared(
                &self.model_runtime,
                model,
                crate::core::messages::convert_to_llm(&messages),
                ResolveModelOptions {
                    reason: ModelRouteReason::Direct,
                    thinking_level: state.thinking_level,
                    failed: None,
                    state: None,
                    signal: Some(signal.clone()),
                },
            )
            .await
            .map_err(|error| {
                if signal.is_cancelled() {
                    CompactionFailure::Cancelled
                } else {
                    CompactionFailure::Failed(error)
                }
            })?;
            (route.model.model.clone(), route.thinking_level)
        } else {
            (model.clone(), state.thinking_level)
        };
        let model = &model;
        let uses_session_stream =
            !self.custom_stream && Arc::ptr_eq(&self.agent.stream_fn(), &self.initial_stream_fn);
        let bare = SummarizationRequest {
            model: model.clone(),
            api_key: None,
            headers: ProviderHeaders::default(),
            env: ProviderEnv::default(),
            thinking_level,
        };
        if uses_session_stream {
            return Ok(bare);
        }
        let runtime = self.model_runtime.clone();
        let auth_model = model.clone();
        let auth_signal = signal.clone();
        let handle = tokio::runtime::Handle::current();
        let resolved = tokio::task::spawn_blocking(move || {
            let guard = runtime.lock();
            handle.block_on(guard.get_model_auth(
                &auth_model,
                AuthResolutionOverrides {
                    signal: Some(&auth_signal),
                    ..Default::default()
                },
            ))
        })
        .await
        .map_err(|error| CompactionFailure::Failed(error.to_string()))?;
        match resolved {
            Ok(Some(result)) => {
                let request_model = match &result.auth.base_url {
                    Some(base_url) => {
                        let mut changed = (**model).clone();
                        changed.base_url = base_url.clone();
                        Arc::new(changed)
                    }
                    None => model.clone(),
                };
                Ok(SummarizationRequest {
                    model: request_model,
                    api_key: result.auth.api_key,
                    headers: result.auth.headers,
                    env: result.env.unwrap_or_default(),
                    thinking_level,
                })
            }
            Ok(None) => Ok(bare),
            Err(_) => {
                if signal.is_cancelled() {
                    return Err(CompactionFailure::Cancelled);
                }
                Ok(bare)
            }
        }
    }

    pub(super) fn summarization_failure_message(
        &self,
        provider: &str,
        error_info: Option<&StreamErrorInfo>,
        message: String,
    ) -> String {
        match error_info.and_then(|info| info.request_auth_error) {
            Some(RequestAuthErrorKind::MissingResolvedKey) => {
                return self.no_api_key_message(provider);
            }
            Some(
                RequestAuthErrorKind::ProviderNotConfigured | RequestAuthErrorKind::UnknownProvider,
            ) => {}
            None => {
                if message.contains("authHeader requires a resolved API key") {
                    return self.no_api_key_message(provider);
                }
                if !(message.contains("Provider is not configured")
                    || message.contains("Unknown provider"))
                {
                    return message;
                }
            }
        }
        if self.model_runtime.lock().is_using_oauth(provider) {
            return format!(
                "Authentication failed for \"{provider}\". Credentials may have expired or network is unavailable. Run '/login {provider}' to re-authenticate."
            );
        }
        self.no_api_key_message(provider)
    }

    async fn run_default_compaction(
        self: &Arc<Self>,
        preparation: &CompactionPreparation,
        model: &Arc<Model>,
        custom_instructions: Option<&str>,
        signal: &CancellationToken,
        reason: CompactionEventReason,
    ) -> Result<CompactionResult, CompactionFailure> {
        let request = self.summarization_request(model, signal).await?;
        let retry_settings = self.settings.lock().get_retry_settings();
        let retry: Arc<dyn AssistantRetry> = Arc::new(SessionSummarizationRetry {
            policy: RetryPolicy {
                enabled: retry_settings.enabled,
                max_retries: retry_settings.max_retries,
                base_delay_ms: retry_settings.base_delay_ms,
                max_agent_delay_ms: Some(retry_settings.max_agent_delay_ms),
            },
            callbacks: self.summarization_retry_callbacks(SummarizationSource::Compaction(reason)),
        });
        let options = SummarizationOptions {
            api_key: request.api_key,
            headers: request.headers,
            env: request.env,
            signal: Some(signal.clone()),
            thinking_level: Some(request.thinking_level),
            stream_fn: Some(self.agent.stream_fn()),
            retry: Some(retry),
            session_id: None,
        };
        compact(preparation, &request.model, custom_instructions, &options)
            .await
            .map_err(|error| {
                if signal.is_cancelled() {
                    CompactionFailure::Cancelled
                } else {
                    CompactionFailure::Failed(self.summarization_failure_message(
                        &model.provider,
                        match &error {
                            CompactionError::Stream(error) => error.error_info.as_deref(),
                            CompactionError::Message(_) => None,
                        },
                        error.to_string(),
                    ))
                }
            })
    }

    async fn run_extension_before_compact(
        &self,
        preparation: &CompactionPreparation,
        path_entries: &[SessionEntry],
        run: &mut CompactionRun,
    ) -> Result<Option<PreparedCompaction>, CompactionFailure> {
        if !self.runner().has_handlers::<SessionBeforeCompactEvent>() {
            return Ok(None);
        }
        let result = self
            .runner()
            .emit(SessionBeforeCompactEvent {
                preparation: preparation_value(preparation),
                branch_entries: path_entries.to_vec(),
                custom_instructions: run.custom_instructions.clone(),
                reason: extension_reason(run.reason),
                will_retry: run.will_retry,
                signal: run.cancel.clone(),
            })
            .await;
        let Some(result) = result else {
            return Ok(None);
        };
        if result.cancel == Some(true) {
            run.cancelled_by_extension = true;
            return Err(CompactionFailure::Cancelled);
        }
        Ok(result.compaction.map(|compaction| PreparedCompaction {
            summary: compaction.summary,
            first_kept_entry_id: compaction.first_kept_entry_id,
            tokens_before: compaction.tokens_before as i64,
            usage: compaction.usage,
            details: compaction.details,
            from_extension: true,
        }))
    }

    fn append_compaction_entry(
        &self,
        prepared: PreparedCompaction,
    ) -> Result<(CompactionResult, Option<SessionEntry>), CompactionFailure> {
        let PreparedCompaction {
            summary,
            first_kept_entry_id,
            tokens_before,
            usage,
            details,
            from_extension,
        } = prepared;
        let new_entries = {
            let mut manager = self.session_manager.lock();
            manager
                .append_compaction(
                    &summary,
                    first_kept_entry_id.as_deref(),
                    tokens_before.max(0) as u64,
                    SummaryMetadata {
                        details: details.clone(),
                        from_hook: Some(from_extension),
                        usage: usage.clone(),
                    },
                )
                .map_err(|error| CompactionFailure::Failed(error.to_string()))?;
            manager.get_entries()
        };
        self.refresh_finalized_context();
        let estimated_tokens_after: i64 = self
            .session_manager
            .lock()
            .build_session_projection()
            .messages
            .iter()
            .map(|message| estimate_tokens(message))
            .sum();
        let saved = new_entries
            .into_iter()
            .find(|entry| entry["type"] == "compaction" && entry["summary"] == summary.as_str());
        let result = CompactionResult {
            summary,
            first_kept_entry_id: first_kept_entry_id.unwrap_or_default(),
            tokens_before,
            estimated_tokens_after: Some(estimated_tokens_after),
            usage,
            details,
        };
        Ok((result, saved))
    }

    async fn emit_session_compact(
        &self,
        entry: SessionEntry,
        from_extension: bool,
        reason: CompactionEventReason,
        will_retry: bool,
    ) {
        self.runner()
            .emit(SessionCompactEvent {
                compaction_entry: entry,
                from_extension,
                reason: extension_reason(reason),
                will_retry,
            })
            .await;
    }

    async fn execute_compaction(
        self: &Arc<Self>,
        preparation: &CompactionPreparation,
        path_entries: &[SessionEntry],
        model: &Arc<Model>,
        run: &mut CompactionRun,
    ) -> Result<CompactionResult, CompactionFailure> {
        let extension = self
            .run_extension_before_compact(preparation, path_entries, run)
            .await?;
        throw_if_cancelled(&run.cancel)?;
        let prepared = match extension {
            Some(prepared) => {
                run.from_extension = true;
                prepared
            }
            None => {
                let result = self
                    .run_default_compaction(
                        preparation,
                        model,
                        run.custom_instructions.as_deref(),
                        &run.cancel,
                        run.reason,
                    )
                    .await?;
                PreparedCompaction {
                    summary: result.summary,
                    first_kept_entry_id: Some(result.first_kept_entry_id),
                    tokens_before: result.tokens_before,
                    usage: result.usage,
                    details: result.details,
                    from_extension: false,
                }
            }
        };
        throw_if_cancelled(&run.cancel)?;
        let from_extension = prepared.from_extension;
        let (result, saved) = self.append_compaction_entry(prepared)?;
        if let Some(entry) = saved {
            self.emit_session_compact(entry, from_extension, run.reason, run.will_retry)
                .await;
        }
        Ok(result)
    }

    async fn run_manual_compaction(
        self: &Arc<Self>,
        run: &mut CompactionRun,
    ) -> Result<CompactionResult, CompactionFailure> {
        let Some(model) = self.current_model() else {
            return Err(CompactionFailure::Failed(self.no_model_message()));
        };
        let settings = self
            .compaction_settings(Some(&model))
            .map_err(CompactionFailure::Failed)?;
        let path_entries = self.session_manager.lock().get_branch(None);
        let Some(preparation) = prepare_compaction(&path_entries, settings) else {
            let already = path_entries
                .last()
                .is_some_and(|entry| entry["type"] == "compaction");
            return Err(CompactionFailure::Failed(
                if already {
                    "Already compacted"
                } else {
                    "Nothing to compact (session too small)"
                }
                .to_owned(),
            ));
        };
        self.execute_compaction(&preparation, &path_entries, &model, run)
            .await
    }

    pub(super) fn exceeds_compaction_threshold(
        &self,
        model: &Model,
        projection: &SessionProjection,
    ) -> bool {
        if model.context_window <= 0 {
            return false;
        }
        let current = self.current_model();
        let Ok(settings) = self.compaction_settings(current.as_deref()) else {
            return false;
        };
        let branch = self.session_manager.lock().get_branch(None);
        should_compact(
            estimate_projected_context_tokens(projection, &branch).tokens,
            model.context_window,
            &settings,
        )
    }

    pub(super) async fn compact_before_next_assistant_response(
        self: &Arc<Self>,
    ) -> crate::core::session_manager::SessionProjection {
        let projection = self.session_manager.lock().build_session_projection();
        let Some(model) = self.current_model() else {
            return projection;
        };
        if is_virtual_model(&model.api) || !self.exceeds_compaction_threshold(&model, &projection) {
            return projection;
        }
        self.run_auto_compaction(CompactionEventReason::Threshold, false)
            .await;
        self.session_manager.lock().build_session_projection()
    }

    pub(super) async fn check_compaction(
        self: &Arc<Self>,
        message: &Arc<AssistantMessage>,
        skip_aborted_check: bool,
    ) -> bool {
        let inner = self.clone();
        let run = move |reason, will_retry| -> BoxFuture<'static, bool> {
            let inner = inner.clone();
            Box::pin(async move { inner.run_auto_compaction(reason, will_retry).await })
        };
        self.check_compaction_with(message, skip_aborted_check, &run)
            .await
    }

    pub(super) async fn check_compaction_with(
        self: &Arc<Self>,
        message: &Arc<AssistantMessage>,
        skip_aborted_check: bool,
        run: &AutoCompactionRunner<'_>,
    ) -> bool {
        let current = self.current_model();
        let settings = match self.compaction_settings(current.as_deref()) {
            Ok(settings) => settings,
            Err(error) => {
                self.report_runtime_error("compaction", error);
                return false;
            }
        };
        if !settings.enabled {
            return false;
        }
        if skip_aborted_check && message.stop_reason == StopReason::Aborted {
            return false;
        }

        let message_model = self.model_for_message(message);
        let same_model = message_model.is_some();
        let context_window = message_model
            .as_ref()
            .or(current.as_ref())
            .map_or(0, |model| model.context_window);

        let branch = self.session_manager.lock().get_branch(None);
        let compaction_timestamp = get_latest_compaction_entry(&branch)
            .map(|entry| entry["timestamp"].as_str().and_then(timestamp_ms));
        if let Some(compaction_timestamp) = compaction_timestamp
            && compaction_timestamp.is_some_and(|timestamp| message.timestamp <= timestamp)
        {
            return false;
        }

        let projection = self.session_manager.lock().build_session_projection();
        let target = AgentMessage::Llm(Message::Assistant(message.clone()));
        let assistant_entry_id = self.find_persisted_message_entry_id(&target);
        let assistant_is_projected = assistant_entry_id.as_ref().is_none_or(|id| {
            projection.entries.iter().any(|entry| {
                entry.source_entry["id"].as_str() == Some(id.as_str())
                    && entry
                        .messages
                        .iter()
                        .any(|projected| projected["role"] == "assistant")
            })
        });
        let assistant_index = assistant_entry_id.as_ref().and_then(|id| {
            branch
                .iter()
                .position(|entry| entry["id"].as_str() == Some(id.as_str()))
        });
        let entries_after: &[SessionEntry] = match assistant_index {
            Some(index) => &branch[index + 1..],
            None => &[],
        };
        let has_post_assistant_context_edit = entries_after
            .iter()
            .any(|entry| entry["type"] == "context_edit");
        let latest_assistant_edit = entries_after.iter().rev().find(|entry| {
            entry["type"] == "context_edit"
                && assistant_entry_id
                    .as_deref()
                    .is_some_and(|id| entry["targetId"].as_str() == Some(id))
        });
        let assistant_retained_for_explicit_recovery = assistant_entry_id.is_none()
            || (!entries_after
                .iter()
                .any(|entry| entry["type"] == "compaction")
                && !latest_assistant_edit.is_some_and(|entry| entry["replacement"].is_null()));
        let assistant_usage_matches_projection =
            assistant_is_projected && !has_post_assistant_context_edit;
        let explicit_overflow =
            message.stop_reason == StopReason::Error && is_context_overflow(message, None);
        let context_overflow = same_model
            && ((explicit_overflow && assistant_retained_for_explicit_recovery)
                || (assistant_usage_matches_projection
                    && is_context_overflow(message, Some(context_window))));
        let recoverable_length = message_model.as_ref().is_some_and(|model| {
            assistant_is_projected && is_recoverable_length(message, model.max_tokens)
        });
        if context_overflow || recoverable_length {
            let will_retry = message.stop_reason != StopReason::Stop;
            if !will_retry {
                return run(CompactionEventReason::Overflow, false).await;
            }
            let attempted = self.state.lock().overflow_recovery_attempted;
            if attempted {
                let error_message = if context_overflow {
                    OVERFLOW_RECOVERY_FAILED
                } else {
                    TRUNCATED_RECOVERY_FAILED
                };
                self.emit(AgentSessionEvent::CompactionEnd {
                    reason: CompactionEventReason::Overflow,
                    result: None,
                    aborted: false,
                    will_retry: false,
                    error_message: Some(error_message.to_owned()),
                });
                self.emit_session_compact_failed(
                    CompactionEventReason::Overflow,
                    Some(error_message.to_owned()),
                    false,
                    false,
                    false,
                )
                .await;
                return false;
            }
            self.state.lock().overflow_recovery_attempted = true;
            if let Err(error) = self.omit_recovery_attempt(message) {
                self.report_runtime_error("compaction", error);
                return false;
            }
            let retry = run(CompactionEventReason::Overflow, will_retry).await;
            if retry {
                self.state.lock().failed_response = Some(message.clone());
            }
            return retry;
        }

        let has_context_edits = projection
            .entries
            .iter()
            .any(|entry| entry.source_entry["type"] == "context_edit");
        let direct_context_tokens = calculate_context_tokens(&message.usage);
        let context_tokens = if has_context_edits {
            estimate_projected_context_tokens(&projection, &branch).tokens
        } else if message.stop_reason == StopReason::Error || direct_context_tokens == 0 {
            let messages: Vec<crate::core::messages::AgentMessage> =
                self.agent.state().messages.iter().map(to_core).collect();
            let estimate = estimate_context_tokens(&messages);
            if let Some(index) = estimate.last_usage_index {
                let usage_message = &messages[index];
                if let Some(compaction_timestamp) = compaction_timestamp
                    && usage_message["role"] == "assistant"
                    && let (Some(usage_timestamp), Some(compaction_timestamp)) =
                        (usage_message["timestamp"].as_i64(), compaction_timestamp)
                    && usage_timestamp <= compaction_timestamp
                {
                    return false;
                }
            }
            estimate.tokens
        } else {
            direct_context_tokens
        };
        if should_compact(context_tokens, context_window, &settings) {
            return run(CompactionEventReason::Threshold, false).await;
        }
        false
    }

    pub(super) async fn run_auto_compaction(
        self: &Arc<Self>,
        reason: CompactionEventReason,
        will_retry: bool,
    ) -> bool {
        let mut run = CompactionRun::new(reason, will_retry, None, CancellationToken::new());
        let _reservation = ReservationGuard::new(self, run.registration.clone(), |state, token| {
            if state
                .auto_compaction_cancel
                .as_ref()
                .is_some_and(|slot| Arc::ptr_eq(slot, token))
            {
                state.auto_compaction_cancel = None;
            }
        });
        let outcome = self.auto_compaction_body(&mut run).await;
        match outcome {
            Ok(proceed) => proceed,
            Err(failure) => {
                if run.started {
                    let aborted = run.aborted(&failure);
                    let message = failure.message();
                    let error_message = if aborted {
                        None
                    } else if reason == CompactionEventReason::Overflow {
                        Some(format!("Context overflow recovery failed: {message}"))
                    } else {
                        Some(format!("Auto-compaction failed: {message}"))
                    };
                    self.emit(AgentSessionEvent::CompactionEnd {
                        reason,
                        result: None,
                        aborted,
                        will_retry: false,
                        error_message: error_message.clone(),
                    });
                    self.emit_session_compact_failed(
                        reason,
                        error_message,
                        aborted,
                        false,
                        run.from_extension,
                    )
                    .await;
                }
                false
            }
        }
    }

    async fn auto_compaction_body(
        self: &Arc<Self>,
        run: &mut CompactionRun,
    ) -> Result<bool, CompactionFailure> {
        let Some(model) = self.current_model() else {
            return Ok(false);
        };
        let settings = self
            .compaction_settings(Some(&model))
            .map_err(CompactionFailure::Failed)?;
        let path_entries = self.session_manager.lock().get_branch(None);
        let Some(preparation) = prepare_compaction(&path_entries, settings) else {
            return Ok(false);
        };

        self.state.lock().auto_compaction_cancel = Some(run.registration.clone());
        run.started = true;
        self.emit(AgentSessionEvent::CompactionStart { reason: run.reason });
        throw_if_cancelled(&run.cancel)?;

        let result = self
            .execute_compaction(&preparation, &path_entries, &model, run)
            .await?;
        self.emit(AgentSessionEvent::CompactionEnd {
            reason: run.reason,
            result: Some(result),
            aborted: false,
            will_retry: run.will_retry,
            error_message: None,
        });
        if run.will_retry {
            return Ok(true);
        }
        Ok(self.agent.has_queued_messages())
    }
}

fn throw_if_cancelled(cancel: &CancellationToken) -> Result<(), CompactionFailure> {
    if cancel.is_cancelled() {
        Err(CompactionFailure::Cancelled)
    } else {
        Ok(())
    }
}
