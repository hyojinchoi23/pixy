use std::sync::Arc;

use chrono::{DateTime, FixedOffset};
use pixy_agent::{
    AgentContext,
    types::{
        AfterToolCallContext, AgentLoopTurnUpdate, AgentMessage, AgentRequestUpdate,
        AgentToolResult, AgentTurnContext, AgentTurnDecision, BeforeToolCallContext,
        BeforeToolCallResult, PrepareNextTurnContext, PrepareRequestContext,
    },
};
use pixy_ai::types::{
    AssistantMessage, Content, InputContent, Message, StopReason, StreamError, SystemMessage,
    TextContent, ToolResultMessage, UserMessage,
};
use pixy_ai::utils::{event_stream::now_ms, transcript::get_current_tools};
use serde_json::{Value, json};

use crate::core::{
    compaction::estimate_projected_context_tokens,
    extensions::{
        AgentActivityOutcome, BoundaryContextPreview, ContextEvent, ContextWithSystemEvent,
        ExtensionError, ModelRouteReason, SessionBoundaryDraft, ToolCallEvent, ToolInvocation,
        ToolResultEvent, TurnEndEvent,
    },
    host_context::HOST_CONTEXT_ROLE,
    messages::{AgentMessage as CoreMessage, convert_to_llm},
    model_runtime::{ResolveModelOptions, resolve_shared},
    session_manager::{
        NewSessionOptions, SessionEntry, SessionProjection, SessionSource, SessionStorage,
        SummaryMetadata,
    },
    system_prompt::{NormalizedBuildSystemPromptOptions, normalize_build_system_prompt_options},
    virtual_models::{
        VIRTUAL_MODEL_STATE_ENTRY, VirtualModelStateData, get_virtual_model_state, is_virtual_model,
    },
};

use super::{
    convert::{as_assistant, from_core, message_ptr, to_core},
    meter::{prepare_meter, replay_meter},
    session::Inner,
    shell_tasks::TASK_NOTICE_GROUP,
    types::{AgentSessionEvent, CompactionEventReason},
};
use crate::utils::tool_result_images::{
    NormalizeToolResultImagesOptions, normalize_tool_result_images,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Boundary {
    TurnEnd,
    BeforeSettle,
}

impl Inner {
    pub(super) fn install_agent_hooks(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let hooks = self.tool_call_hooks(None);
        self.agent.update_options(move |options| {
            options.hooks.tool_calls = hooks;

            let previous_prepare = options.hooks.prepare_request.clone();
            let request_weak = weak.clone();
            options.hooks.prepare_request = Some(Arc::new(move |(request, signal)| {
                let weak = request_weak.clone();
                let previous = previous_prepare.clone();
                Box::pin(async move {
                    let Some(inner) = weak.upgrade() else {
                        return Ok(None);
                    };
                    let mut update = inner.prepare_request(request, signal, previous).await?;
                    if let Some(update) = update.as_mut()
                        && let Some(context) = update.context.as_mut()
                    {
                        let settings = inner.settings.lock().get_settings();
                        let message = prepare_meter(
                            &context.messages,
                            &settings,
                            update
                                .model
                                .as_ref()
                                .map_or(0, |model| model.context_window),
                        );
                        if let Some(message) = message {
                            inner.persist_message(&message, &message)?;
                            context.messages.push(message);
                        }
                    }
                    if inner.settings.lock().bash_background_tasks_enabled()
                        && let Some(context) =
                            update.as_mut().and_then(|update| update.context.as_mut())
                    {
                        inner.shell_tasks.report_completions(|content| {
                            let notice = AgentMessage::Custom(Arc::new(json!({
                                "role": HOST_CONTEXT_ROLE,
                                "group": TASK_NOTICE_GROUP,
                                "content": content,
                                "timestamp": now_ms(),
                            })));
                            inner.persist_message(&notice, &notice)?;
                            context.messages.push(notice);
                            Ok::<_, StreamError>(())
                        })?;
                    }
                    Ok(update)
                })
            }));

            let previous_next = options.hooks.prepare_next_turn.clone();
            let next_weak = weak.clone();
            options.hooks.prepare_next_turn = Some(Arc::new(move |(turn, signal)| {
                let weak = next_weak.clone();
                let previous = previous_next.clone();
                Box::pin(async move {
                    let Some(inner) = weak.upgrade() else {
                        return Ok(None);
                    };
                    inner.prepare_next_turn(turn, signal, previous).await
                })
            }));

            let previous_finish = options.hooks.finish_turn.clone();
            let finish_weak = weak.clone();
            options.hooks.finish_turn = Some(Arc::new(move |(turn, signal)| {
                let weak = finish_weak.clone();
                let previous = previous_finish.clone();
                Box::pin(async move {
                    let Some(inner) = weak.upgrade() else {
                        return Ok(None);
                    };
                    inner.finish_turn(turn, signal, previous).await
                })
            }));

            let previous_transform = options.hooks.transform_context.clone();
            let transform_weak = weak.clone();
            options.hooks.transform_context = Some(Arc::new(move |(messages, signal)| {
                let weak = transform_weak.clone();
                let previous = previous_transform.clone();
                Box::pin(async move {
                    let messages = match previous {
                        Some(previous) => previous((messages, signal)).await?,
                        None => messages,
                    };
                    match weak.upgrade() {
                        Some(inner) => Ok(inner.project_transcript(messages).await),
                        None => Ok(messages),
                    }
                })
            }));

            if options.hooks.convert_to_llm.is_none() {
                let convert_weak = weak.clone();
                options.hooks.convert_to_llm = Some(Arc::new(move |messages| {
                    let weak = convert_weak.clone();
                    Box::pin(async move {
                        let block_images = weak
                            .upgrade()
                            .is_some_and(|inner| inner.settings.lock().get_block_images());
                        Ok(convert_messages_to_llm(messages, block_images))
                    })
                }));
            }
        });
    }

    pub(super) async fn before_tool_call(
        &self,
        context: &mut BeforeToolCallContext,
        parent: Option<String>,
    ) -> Result<Option<BeforeToolCallResult>, StreamError> {
        if !self.runner().has_handlers::<ToolCallEvent>() {
            return Ok(None);
        }
        let input = context.args.as_object().cloned().unwrap_or_default();
        let mut event = ToolCallEvent {
            call: ToolInvocation {
                tool_call_id: context.tool_call.id.clone(),
                tool_name: self
                    .registered_tool_name(&context.tool_call.name)
                    .to_owned(),
                parent_tool_call_id: parent,
            },
            input,
        };
        let result = self
            .runner()
            .emit_tool_call(&mut event)
            .await
            .map_err(StreamError::new)?;
        if context.args.is_object() {
            context.args = Value::Object(event.input);
        }
        Ok(result)
    }

    pub(super) async fn after_tool_call(
        &self,
        context: AfterToolCallContext,
        parent: Option<String>,
    ) -> Result<Option<AgentToolResult>, StreamError> {
        let AfterToolCallContext {
            call,
            result,
            is_error,
        } = context;
        let hook_result = if self.runner().has_handlers::<ToolResultEvent>() {
            self.runner()
                .emit_tool_result(ToolResultEvent {
                    call: ToolInvocation {
                        tool_call_id: call.tool_call.id.clone(),
                        tool_name: self.registered_tool_name(&call.tool_call.name).to_owned(),
                        parent_tool_call_id: parent,
                    },
                    input: call.args.as_object().cloned().unwrap_or_default(),
                    result: result.clone(),
                })
                .await
        } else {
            None
        };
        let content: Vec<InputContent> = hook_result
            .as_ref()
            .and_then(|hook| hook.content.clone())
            .or_else(|| result.content.clone())
            .unwrap_or_default();
        let options = NormalizeToolResultImagesOptions {
            auto_resize_images: Some(self.settings.lock().get_image_auto_resize()),
            resize_options: self.limits_resize_options(),
        };
        let normalized = normalize_tool_result_images(&content, Some(&options)).await;
        if hook_result.is_none() && normalized.is_none() {
            return Ok(None);
        }
        let (details, structured, hook_error, usage) = match &hook_result {
            Some(hook) => (
                hook.details.clone(),
                hook.structured_content.clone(),
                hook.is_error,
                hook.usage.clone(),
            ),
            None => (None, result.structured_content.clone(), None, None),
        };
        Ok(Some(AgentToolResult {
            content: Some(normalized.unwrap_or(content)),
            details,
            structured_content: structured,
            usage,
            is_error: Some(hook_error.unwrap_or(is_error)),
            terminate: None,
        }))
    }

    async fn prepare_request(
        self: &Arc<Self>,
        _request: PrepareRequestContext,
        signal: Option<tokio_util::sync::CancellationToken>,
        previous: Option<pixy_agent::types::PrepareRequest>,
    ) -> Result<Option<AgentRequestUpdate>, StreamError> {
        let (failed, first_date) = {
            let mut state = self.state.lock();
            (
                state.failed_response.take(),
                state.first_request_prompt_date.take(),
            )
        };
        let date = first_date.unwrap_or_else(|| self.environment.prompt_date());
        let (mut update, mut projection) = self
            .prepare_request_base(signal.clone(), previous.clone(), date)
            .await?;
        let state = self.agent.state();
        let model = update.model.clone().unwrap_or(state.model);
        let thinking_level = update.thinking_level.unwrap_or(state.thinking_level);
        if !is_virtual_model(&model.api) {
            return Ok(Some(update));
        }

        let messages = update
            .context
            .as_ref()
            .map(|context| context.messages.clone())
            .unwrap_or_default();
        let last_response = messages
            .iter()
            .rposition(|message| as_assistant(message).is_some());
        let user_turn = messages[last_response.map_or(0, |index| index + 1)..]
            .iter()
            .any(|message| matches!(message, AgentMessage::Llm(Message::User(_))));
        let branch = self.session_manager.lock().get_branch(None);
        let route_state = get_virtual_model_state(&branch, &model.provider, &model.id);
        let core: Vec<CoreMessage> = messages.iter().map(to_core).collect();
        let route = resolve_shared(
            &self.model_runtime,
            &model,
            convert_to_llm(&core),
            ResolveModelOptions {
                reason: if failed.is_some() {
                    ModelRouteReason::Retry
                } else if user_turn {
                    ModelRouteReason::User
                } else {
                    ModelRouteReason::Continuation
                },
                thinking_level,
                failed,
                state: route_state.clone(),
                signal: signal.clone(),
            },
        )
        .await
        .map_err(StreamError::new)?;
        if let Some(new_state) = route.state.clone()
            && route_state.as_ref() != Some(&new_state)
        {
            let data = serde_json::to_value(VirtualModelStateData {
                provider: model.provider.clone(),
                model_id: model.id.clone(),
                state: new_state,
            })
            .unwrap_or(Value::Null);
            let entry = {
                let mut manager = self.session_manager.lock();
                let id = manager
                    .append_custom_entry(VIRTUAL_MODEL_STATE_ENTRY, Some(data))
                    .map_err(|error| StreamError::new(error.to_string()))?;
                manager.get_entry(&id).cloned()
            };
            if let Some(entry) = entry {
                self.emit(AgentSessionEvent::EntryAppended { entry });
            }
        }
        if self.exceeds_compaction_threshold(&route.model, &projection) {
            self.run_auto_compaction(CompactionEventReason::Threshold, false)
                .await;
            (update, projection) = self.prepare_request_base(signal, previous, date).await?;
        }
        let _ = projection;
        update.model = Some(route.model.model.clone());
        update.thinking_level = Some(route.thinking_level);
        Ok(Some(update))
    }

    async fn prepare_request_base(
        &self,
        signal: Option<tokio_util::sync::CancellationToken>,
        previous: Option<pixy_agent::types::PrepareRequest>,
        date: DateTime<FixedOffset>,
    ) -> Result<(AgentRequestUpdate, SessionProjection), StreamError> {
        let state = self.agent.state();
        let mut projection = self.session_manager.lock().build_session_projection();
        let (host_options, send_environment_section) = {
            let state = self.state.lock();
            let options = state
                .run_system_prompt_options
                .as_ref()
                .or(state.base_system_prompt_options.as_ref());
            (
                options.filter(|options| options.host_context).cloned(),
                options.is_some_and(|options| {
                    !options.host_context && options.force_system_prompt.is_none()
                }),
            )
        };
        let updates = if let Some(options) = host_options {
            self.host_context_updates(&options, &projection.messages, date)
                .map_err(StreamError::new)?
        } else if send_environment_section {
            Vec::from_iter(Self::environment_section_update(&projection.messages, date))
        } else {
            Vec::new()
        };
        if !updates.is_empty() {
            for update in updates {
                self.persist_message(&update, &update)?;
            }
            projection = self.session_manager.lock().build_session_projection();
        }
        let canonical = AgentContext {
            messages: self.adopt_projection(&projection),
            tools: Some(state.tools.clone()),
        };
        let previous_update = match previous {
            Some(previous) => {
                previous((
                    PrepareRequestContext {
                        context: canonical.clone(),
                        model: state.model.clone(),
                        thinking_level: state.thinking_level,
                    },
                    signal,
                ))
                .await?
            }
            None => None,
        };
        let mut update = previous_update.unwrap_or_default();
        if update.context.is_none() {
            update.context = Some(canonical);
        }
        if update.model.is_none() {
            update.model = Some(state.model);
        }
        if update.thinking_level.is_none() {
            update.thinking_level = Some(state.thinking_level);
        }
        Ok((update, projection))
    }

    async fn prepare_next_turn(
        self: &Arc<Self>,
        turn: PrepareNextTurnContext,
        signal: Option<tokio_util::sync::CancellationToken>,
        previous: Option<pixy_agent::types::PrepareNextTurn>,
    ) -> Result<Option<AgentLoopTurnUpdate>, StreamError> {
        let projected = self.compact_before_next_assistant_response().await;
        let context = AgentContext {
            messages: self.adopt_projection(&projected),
            ..turn.context.clone()
        };
        let previous_update = match previous {
            Some(previous) => {
                previous((
                    AgentTurnContext {
                        context: context.clone(),
                        ..turn
                    },
                    signal,
                ))
                .await?
            }
            None => None,
        };
        let mut update = previous_update.unwrap_or_default();
        let next_context = update.context.take().unwrap_or(context);
        let options = {
            let state = self.state.lock();
            let base = state.base_system_prompt_options.clone();
            let run = state.run_system_prompt_options.clone();
            let Some(base) = base else { return Ok(None) };
            let mut options = run.unwrap_or_else(|| base.clone());
            let mut snippets = base.tool_snippets.clone();
            snippets.extend(options.tool_snippets.clone());
            let mut guidelines = base.tool_guidelines.clone();
            guidelines.extend(options.tool_guidelines.clone());
            options.tool_snippets = snippets;
            options.tool_guidelines = guidelines;
            options
        };
        let options = normalize_options_struct(options);
        let mut options = options;
        let patch = self
            .prepare_prompt_and_tool_loadout(
                &mut options,
                false,
                Some(&next_context.messages),
                None,
            )
            .map_err(StreamError::new)?;
        self.state.lock().run_system_prompt_options = Some(options);
        let state = self.agent.state();
        if let Some(patch) = patch {
            update.messages.push(patch);
        }
        update.context = Some(AgentContext {
            messages: next_context.messages,
            tools: Some(state.tools),
        });
        update.model = Some(state.model);
        update.thinking_level = Some(state.thinking_level);
        Ok(Some(update))
    }

    async fn finish_turn(
        self: &Arc<Self>,
        turn: AgentTurnContext,
        signal: Option<tokio_util::sync::CancellationToken>,
        previous: Option<pixy_agent::types::FinishTurn>,
    ) -> Result<Option<AgentTurnDecision>, StreamError> {
        let turn_message = self.effective_message(&turn.message);
        let turn_results: Vec<Message> = turn
            .tool_results
            .iter()
            .map(|result| self.effective_llm(result))
            .collect();
        if let Some(ptr) = message_ptr(&turn_message) {
            self.state.lock().boundary_dispatched.insert(ptr);
        }
        let extension_continue = self
            .dispatch_turn_end_boundary(&turn_message, &turn_results)
            .await;
        let previous_decision = match previous {
            Some(previous) => previous((turn, signal)).await?,
            None => None,
        };
        if previous_decision == Some(AgentTurnDecision::End) {
            return Ok(previous_decision);
        }
        if extension_continue || previous_decision == Some(AgentTurnDecision::Continue) {
            return Ok(Some(AgentTurnDecision::Continue));
        }
        Ok(None)
    }

    async fn project_transcript(&self, messages: Vec<AgentMessage>) -> Vec<AgentMessage> {
        let mut messages = if self.runner().has_handlers::<ContextEvent>()
            || self.runner().has_handlers::<ContextWithSystemEvent>()
        {
            let core: Vec<CoreMessage> = messages.iter().map(to_core).collect();
            let emitted = self.runner().emit_context(core).await;
            emitted.iter().filter_map(from_core).collect()
        } else {
            messages
        };
        if let Some(loadout) = self.tool_loadout()
            && loadout.has_hidden_declarations()
        {
            messages = messages
                .into_iter()
                .map(|message| match message {
                    AgentMessage::Llm(Message::System(system))
                        if !system.tools_added.is_empty() || !system.tools_removed.is_empty() =>
                    {
                        let mut system = system;
                        let inner = Arc::make_mut(&mut system);
                        inner
                            .tools_added
                            .retain(|tool| !loadout.hides_declaration(&tool.name));
                        inner
                            .tools_removed
                            .retain(|tool| !loadout.hides_declaration(&tool.name));
                        AgentMessage::Llm(Message::System(system))
                    }
                    other => other,
                })
                .collect();
        }
        let forced = self
            .state
            .lock()
            .run_system_prompt_options
            .as_ref()
            .and_then(|options| options.force_system_prompt.clone());
        if let Some(forced) = forced {
            let llm: Vec<Message> = messages
                .iter()
                .filter_map(|message| message.as_llm().cloned())
                .collect();
            let tools = get_current_tools(llm.iter());
            let timestamp = messages
                .iter()
                .find_map(|message| match message {
                    AgentMessage::Llm(Message::System(system)) => Some(system.timestamp),
                    _ => None,
                })
                .unwrap_or_else(now_ms);
            let head = AgentMessage::Llm(Message::System(Arc::new(SystemMessage {
                content: Content::Text(forced),
                sections: Default::default(),
                tools_added: tools,
                tools_removed: Vec::new(),
                timestamp,
            })));
            messages = std::iter::once(head)
                .chain(messages.into_iter().filter(|message| !message.is_system()))
                .collect();
        }
        messages.into_iter().map(replay_meter).collect()
    }

    pub(super) fn adopt_projection(&self, projection: &SessionProjection) -> Vec<AgentMessage> {
        let messages: Vec<AgentMessage> =
            projection.messages.iter().filter_map(from_core).collect();
        let ids = projected_entry_ids(projection);
        let mut state = self.state.lock();
        for (message, id) in messages.iter().zip(ids) {
            if let Some(ptr) = message_ptr(message) {
                state.entry_ids_by_message.insert(ptr, id);
            }
        }
        messages
    }

    pub(super) fn find_persisted_message_entry_id(&self, message: &AgentMessage) -> Option<String> {
        if let Some(ptr) = message_ptr(message)
            && let Some(id) = self.state.lock().entry_ids_by_message.get(&ptr)
        {
            return Some(id.clone());
        }
        self.projected_message_entry_id(message)
    }

    fn projected_message_entry_id(&self, message: &AgentMessage) -> Option<String> {
        let ptr = message_ptr(message)?;
        let index = self
            .agent
            .state()
            .messages
            .iter()
            .position(|candidate| message_ptr(candidate) == Some(ptr))?;
        let projection = self.session_manager.lock().build_session_projection();
        let id = projected_entry_ids(&projection).into_iter().nth(index)?;
        self.state
            .lock()
            .entry_ids_by_message
            .insert(ptr, id.clone());
        Some(id)
    }

    pub(super) async fn dispatch_turn_end_boundary(
        self: &Arc<Self>,
        message: &AgentMessage,
        tool_results: &[Message],
    ) -> bool {
        let Some(assistant) = as_assistant(message) else {
            return false;
        };
        let outcome = outcome_of(&assistant);
        self.state.lock().last_activity_outcome = outcome;
        let message_entry_id = self.find_persisted_message_entry_id(message);
        if !self.runner().has_handlers::<TurnEndEvent>() {
            return false;
        }
        let Some(message_entry_id) = message_entry_id else {
            self.runner().emit_error(ExtensionError {
                extension_path: "<boundary>".into(),
                event: "turn_end".into(),
                error: "turn_end could not resolve the persisted assistant entry ID".into(),
            });
            return false;
        };
        let results: Vec<Arc<ToolResultMessage>> = tool_results
            .iter()
            .filter_map(|message| match message {
                Message::ToolResult(result) => Some(result.clone()),
                _ => None,
            })
            .collect();
        let tool_result_entry_ids: Vec<String> = results
            .iter()
            .filter_map(|result| {
                self.find_persisted_message_entry_id(&AgentMessage::Llm(Message::ToolResult(
                    result.clone(),
                )))
            })
            .collect();
        let turn_index = self.state.lock().turn_index;
        let base = TurnEndEvent {
            turn_index,
            message: to_core(message),
            tool_results: results,
            message_entry_id,
            tool_result_entry_ids,
            proposal: Default::default(),
            outcome,
        };
        let inner = self.clone();
        let dispatched = self
            .runner()
            .emit_boundary(base, move |drafts| {
                let inner = inner.clone();
                let drafts = drafts.to_vec();
                Box::pin(async move { inner.build_boundary_context(&drafts, Boundary::TurnEnd) })
            })
            .await;
        let Ok(dispatched) = dispatched else {
            return false;
        };
        self.commit_boundary_drafts(&dispatched.proposal.entries);
        if dispatched.proposal.should_continue
            && !self
                .build_boundary_context(&[], Boundary::TurnEnd)
                .map(|context| context.can_continue)
                .unwrap_or(false)
        {
            self.report_invalid_boundary_continuation("turn_end");
            return false;
        }
        dispatched.proposal.should_continue
    }

    pub(super) fn report_invalid_boundary_continuation(&self, event: &str) {
        self.runner().emit_error(ExtensionError {
            extension_path: "<boundary>".into(),
            event: event.to_owned(),
            error: format!("{event} requested continuation without runnable model context"),
        });
    }

    pub(super) fn apply_boundary_drafts(
        manager: &mut dyn SessionStorage,
        drafts: &[SessionBoundaryDraft],
    ) -> Result<Vec<SessionEntry>, String> {
        let mut appended = Vec::new();
        for draft in drafts {
            let id = match draft {
                SessionBoundaryDraft::Custom { custom_type, data } => {
                    manager.append_custom_entry(custom_type, data.clone())
                }
                SessionBoundaryDraft::CustomMessage(message) => manager
                    .append_custom_message_entry(
                        &message.custom_type,
                        serde_json::to_value(&message.content).unwrap_or(Value::Null),
                        message.display,
                        message.details.clone(),
                    ),
                SessionBoundaryDraft::ContextEdit {
                    target_id,
                    replacement,
                } => manager.append_context_edit(target_id, replacement.clone()),
                SessionBoundaryDraft::Compaction {
                    summary,
                    first_kept_entry_id,
                    details,
                    usage,
                } => {
                    let tokens = estimate_projected_context_tokens(
                        &manager.build_session_projection(),
                        &manager.get_branch(None),
                    )
                    .tokens;
                    manager.append_compaction(
                        summary,
                        first_kept_entry_id.as_deref(),
                        tokens.max(0) as u64,
                        SummaryMetadata {
                            details: details.clone(),
                            from_hook: Some(true),
                            usage: usage.clone(),
                        },
                    )
                }
            }
            .map_err(|error| error.to_string())?;
            if let Some(entry) = manager.get_entry(&id) {
                appended.push(entry.clone());
            }
        }
        Ok(appended)
    }

    fn create_boundary_preview(
        &self,
        drafts: &[SessionBoundaryDraft],
    ) -> Result<Box<dyn SessionStorage>, String> {
        let manager = self.session_manager.lock();
        let header = manager
            .get_header()
            .cloned()
            .ok_or_else(|| "Session header is missing".to_owned())?;
        let mut entries = vec![header];
        entries.extend(manager.get_branch(None));
        drop(manager);
        let mut preview = self
            .environment
            .session_storage()
            .open_session(
                &self.environment,
                SessionSource::Memory {
                    options: NewSessionOptions::default(),
                    entries,
                },
            )
            .map_err(|error| error.to_string())?;
        Self::apply_boundary_drafts(&mut *preview, drafts)?;
        Ok(preview)
    }

    pub(super) fn pending_boundary_messages(&self) -> Vec<CoreMessage> {
        let mut messages: Vec<CoreMessage> = self
            .agent
            .peek_queued_messages()
            .iter()
            .map(to_core)
            .collect();
        let state = self.state.lock();
        messages.extend(
            state
                .pending_custom_messages
                .iter()
                .map(custom_message_value),
        );
        messages
    }

    pub(super) fn build_boundary_context(
        &self,
        drafts: &[SessionBoundaryDraft],
        boundary: Boundary,
    ) -> Result<BoundaryContextPreview, String> {
        let preview = self.create_boundary_preview(drafts)?;
        let projection = preview.build_session_projection();
        let pending = self.pending_boundary_messages();
        let llm_core = convert_to_llm(&projection.messages);
        let llm_messages: Vec<Message> = llm_core
            .iter()
            .filter_map(|message| message.to_ai().ok())
            .collect();
        let final_is_assistant = llm_messages
            .last()
            .is_some_and(|message| matches!(message, Message::Assistant(_)));
        let has_non_system = llm_messages
            .iter()
            .any(|message| !matches!(message, Message::System(_)));
        let context_can_continue = has_non_system && !final_is_assistant;
        let pending_custom = !self.state.lock().pending_custom_messages.is_empty();
        let has_queued = self.agent.has_queued_messages();
        let can_continue = context_can_continue
            || pending_custom
            || match boundary {
                Boundary::TurnEnd => has_queued,
                Boundary::BeforeSettle => final_is_assistant && has_queued,
            };
        Ok(BoundaryContextPreview {
            context_entries: projection.entries,
            context_messages: projection.messages,
            llm_messages,
            pending_messages: pending,
            can_continue,
        })
    }

    pub(super) fn commit_boundary_drafts(&self, drafts: &[SessionBoundaryDraft]) {
        let appended = {
            let mut manager = self.session_manager.lock();
            Self::apply_boundary_drafts(&mut **manager, drafts).unwrap_or_default()
        };
        self.refresh_finalized_context();
        for entry in appended {
            self.emit(AgentSessionEvent::EntryAppended { entry });
        }
    }
}

pub(super) fn outcome_of(message: &AssistantMessage) -> AgentActivityOutcome {
    match message.stop_reason {
        StopReason::Aborted => AgentActivityOutcome::Aborted,
        StopReason::Error => AgentActivityOutcome::Error,
        _ => AgentActivityOutcome::Completed,
    }
}

pub(super) fn custom_message_value(
    message: &crate::core::extensions::CustomMessage,
) -> CoreMessage {
    let mut value = json!({
        "role": "custom",
        "customType": message.custom_type,
        "content": serde_json::to_value(&message.content).unwrap_or(Value::Null),
        "display": message.display,
        "timestamp": now_ms(),
    });
    if let Some(details) = &message.details {
        value["details"] = details.clone();
    }
    CoreMessage::new(value)
}

fn normalize_options_struct(
    options: NormalizedBuildSystemPromptOptions,
) -> NormalizedBuildSystemPromptOptions {
    normalize_build_system_prompt_options(crate::core::system_prompt::BuildSystemPromptOptions {
        host_context: options.host_context,
        custom_prompt: options.custom_prompt,
        force_system_prompt: options.force_system_prompt,
        selected_tools: Some(options.selected_tools),
        hidden_tools: options.hidden_tools,
        tool_snippets: options.tool_snippets,
        tool_guidelines: options.tool_guidelines,
        prompt_guidelines: options.prompt_guidelines,
        append_system_prompt: Some(options.append_system_prompt),
        sections: options.sections,
        cwd: options.cwd,
        context_files: options.context_files,
        skills: options.skills,
        docs: options.docs,
    })
}

const IMAGES_DISABLED: &str = "Image reading is disabled.";

fn block_images(content: Vec<InputContent>) -> Vec<InputContent> {
    let mut result: Vec<InputContent> = Vec::new();
    for block in content {
        let replaced = match block {
            InputContent::Image(_) => InputContent::Text(TextContent::from(IMAGES_DISABLED)),
            other => other,
        };
        let duplicate = matches!(
            (&replaced, result.last()),
            (InputContent::Text(current), Some(InputContent::Text(last)))
                if current.text == IMAGES_DISABLED && last.text == IMAGES_DISABLED
        );
        if !duplicate {
            result.push(replaced);
        }
    }
    result
}

fn convert_messages_to_llm(messages: Vec<AgentMessage>, block: bool) -> Vec<Message> {
    let mut converted: Vec<Message> = Vec::new();
    for message in messages {
        match message {
            AgentMessage::Llm(message) => converted.push(message),
            AgentMessage::Partial(partial) => {
                converted.push(Message::Assistant(Arc::new(partial.read(Clone::clone))));
            }
            AgentMessage::Custom(value) => {
                let core = CoreMessage::from(value);
                for message in convert_to_llm(std::slice::from_ref(&core)) {
                    if let Ok(message) = message.to_ai() {
                        converted.push(message);
                    }
                }
            }
        }
    }
    if !block {
        return converted;
    }
    converted
        .into_iter()
        .map(|message| match message {
            Message::User(user) => match &user.content {
                Content::Blocks(blocks)
                    if blocks.iter().any(|b| matches!(b, InputContent::Image(_))) =>
                {
                    Message::User(Arc::new(UserMessage {
                        content: Content::Blocks(block_images(blocks.clone())),
                        timestamp: user.timestamp,
                        host_context: false,
                    }))
                }
                _ => Message::User(user),
            },
            Message::ToolResult(result)
                if result
                    .content
                    .iter()
                    .any(|b| matches!(b, InputContent::Image(_))) =>
            {
                let mut next = (*result).clone();
                next.content = block_images(next.content);
                Message::ToolResult(Arc::new(next))
            }
            other => other,
        })
        .collect()
}

pub(super) fn projected_entry_ids(projection: &SessionProjection) -> Vec<String> {
    projection
        .entries
        .iter()
        .flat_map(|entry| {
            let id = entry.source_entry["id"].as_str().map(str::to_owned);
            entry
                .messages
                .iter()
                .filter(|message| from_core(message).is_some())
                .filter_map(move |_| id.clone())
        })
        .collect()
}
