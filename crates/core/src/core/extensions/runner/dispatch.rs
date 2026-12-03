use std::sync::Arc;

use parking_lot::RwLock;
use pixy_agent::types::BeforeToolCallResult;
use pixy_ai::types::ProviderHeaders;
use serde_json::Value;

use crate::core::messages::{AgentMessage, current_system_message};

use super::*;

impl ExtensionRunner {
    async fn invoke<E: ExtensionEvent>(
        &self,
        path: &Path,
        handler: &ExtensionHandler<E>,
        event: &mut E,
        ctx: &E::Context,
    ) -> Option<E::Output> {
        match handler(event, ctx).await {
            Ok(result) => result,
            Err(error) => {
                self.report(path, E::NAME, error);
                None
            }
        }
    }

    pub async fn emit<E: SessionEvent>(&self, mut event: E) -> Option<E::Output> {
        let ctx = self.create_context();
        let mut result = None;
        for (path, handler) in self.snapshot::<E>() {
            if let Some(current) = self.invoke(&path, &*handler, &mut event, &ctx).await {
                let stop = E::stops_dispatch(&current);
                result = Some(current);
                if stop {
                    break;
                }
            }
        }
        result
    }

    pub(crate) async fn emit_project_trust(
        &self,
        mut event: ProjectTrustEvent,
        ctx: &ProjectTrustContext,
    ) -> (Option<ProjectTrustEventResult>, Vec<ExtensionError>) {
        let mut errors = Vec::new();
        for (extension_path, handler) in self.snapshot::<ProjectTrustEvent>() {
            match handler(&mut event, ctx).await {
                Ok(Some(result)) if result.trusted != ProjectTrustDecision::Undecided => {
                    return (Some(result), errors);
                }
                Ok(_) => {}
                Err(error) => errors.push(ExtensionError {
                    extension_path,
                    event: ProjectTrustEvent::NAME.into(),
                    error,
                }),
            }
        }
        (None, errors)
    }

    pub async fn emit_boundary<E: BoundaryEvent>(
        &self,
        base: E,
        build_context: impl for<'a> Fn(
            &'a [SessionBoundaryDraft],
        ) -> ExtensionFuture<'a, BoundaryContextPreview>,
    ) -> ExtensionResult<BoundaryDispatchResult> {
        let ctx = self.create_context();
        let mut proposal = BoundaryProposal {
            context: build_context(&[]).await?,
            ..BoundaryProposal::default()
        };
        let mut valid = true;
        for (path, handler) in self.snapshot::<E>() {
            let mut event = base.clone();
            let should_continue = proposal.should_continue;
            *event.proposal_mut() = proposal;
            let result = self
                .invoke(&path, &*handler, &mut event, &ctx)
                .await
                .unwrap_or_default();
            proposal = std::mem::take(event.proposal_mut());
            if let Some(entries) = result.entries {
                proposal.entries = entries;
            }
            proposal.should_continue = result.should_continue.unwrap_or(should_continue);

            match build_context(&proposal.entries).await {
                Ok(context) => {
                    proposal.context = context;
                    valid = true;
                }
                Err(error) => {
                    valid = false;
                    self.report(&path, E::NAME, format!("Invalid boundary entries: {error}"));
                }
            }
        }

        if !valid {
            proposal.entries.clear();
            proposal.should_continue = false;
        }
        Ok(BoundaryDispatchResult { proposal, valid })
    }

    pub async fn emit_cache_warming_decision(
        &self,
        mut event: CacheWarmingDecisionEvent,
    ) -> CacheWarmingAction {
        let ctx = self.create_context();
        let mut action = event.action;
        for (path, handler) in self.snapshot::<CacheWarmingDecisionEvent>() {
            if let Some(result) = self.invoke(&path, &*handler, &mut event, &ctx).await
                && let Some(next) = result.action
            {
                action = next;
            }
        }
        action
    }

    pub async fn emit_message_end(&self, event: MessageEndEvent) -> Option<AgentMessage> {
        let ctx = self.create_context();
        let mut current = event.message;
        let mut modified = false;
        for (path, handler) in self.snapshot::<MessageEndEvent>() {
            let mut event = MessageEndEvent {
                message: current.clone(),
            };
            if let Some(result) = self.invoke(&path, &*handler, &mut event, &ctx).await
                && let Some(next) = result.message
            {
                if next["role"] != current["role"] {
                    self.report(
                        &path,
                        MessageEndEvent::NAME,
                        "message_end handlers must return a message with the same role".into(),
                    );
                    continue;
                }
                current = next;
                modified = true;
            }
        }
        modified.then_some(current)
    }

    pub async fn emit_tool_result(
        &self,
        mut event: ToolResultEvent,
    ) -> Option<ToolResultEventResult> {
        let ctx = self.create_context();
        let mut modified = false;
        for (path, handler) in self.snapshot::<ToolResultEvent>() {
            let Some(patch) = self.invoke(&path, &*handler, &mut event, &ctx).await else {
                continue;
            };
            if let Some(content) = patch.content {
                event.result.content = Some(content);
                event.result.structured_content = None;
                modified = true;
            }
            if let Some(details) = patch.details {
                event.result.details = Some(details);
                modified = true;
            }
            if let Some(structured_content) = patch.structured_content {
                event.result.structured_content = Some(structured_content);
                modified = true;
            }
            if let Some(is_error) = patch.is_error {
                event.result.is_error = Some(is_error);
                modified = true;
            }
            if let Some(usage) = patch.usage {
                event.result.usage = Some(usage);
                modified = true;
            }
        }
        modified.then_some(ToolResultEventResult {
            content: event.result.content,
            details: event.result.details,
            structured_content: event.result.structured_content,
            is_error: event.result.is_error,
            usage: event.result.usage,
        })
    }

    pub async fn emit_tool_call(
        &self,
        event: &mut ToolCallEvent,
    ) -> ExtensionResult<Option<BeforeToolCallResult>> {
        let ctx = self.create_context();
        let mut result = None;
        for (_, handler) in self.snapshot::<ToolCallEvent>() {
            if let Some(next) = handler(event, &ctx).await? {
                let block = next.block;
                result = Some(next);
                if block {
                    break;
                }
            }
        }
        Ok(result)
    }

    pub async fn emit_user_bash(
        &self,
        mut event: UserBashEvent,
    ) -> ExtensionResult<Option<UserBashEventResult>> {
        let ctx = self.create_context();
        for (path, handler) in self.snapshot::<UserBashEvent>() {
            match handler(&mut event, &ctx).await {
                Ok(None) => {}
                Ok(Some(result)) => return Ok(Some(result)),
                Err(error) => {
                    self.report(&path, UserBashEvent::NAME, error.clone());
                    return Err(error);
                }
            }
        }
        Ok(None)
    }

    pub async fn emit_context(&self, mut messages: Vec<AgentMessage>) -> Vec<AgentMessage> {
        let ctx = self.create_context();
        for (path, handler) in self.snapshot::<ContextEvent>() {
            let visible: Vec<_> = messages
                .iter()
                .filter(|message| message["role"] != "system")
                .cloned()
                .collect();
            let mut event = ContextEvent {
                messages: visible.clone(),
            };
            let result = match handler(&mut event, &ctx).await {
                Ok(result) => result,
                Err(error) => {
                    self.report(&path, ContextEvent::NAME, error);
                    continue;
                }
            };
            let returned = result
                .and_then(|result| result.messages)
                .unwrap_or(event.messages);
            if !same_messages(&visible, &returned) {
                messages = restore_system_head(&messages)
                    .into_iter()
                    .chain(returned)
                    .collect();
            }
        }

        for (path, handler) in self.snapshot::<ContextWithSystemEvent>() {
            let had_leading_system = has_leading_system(&messages);
            let mut event = ContextWithSystemEvent { messages };
            match handler(&mut event, &ctx).await {
                Ok(result) => {
                    messages = result
                        .and_then(|result| result.messages)
                        .unwrap_or(event.messages);
                    if had_leading_system && !has_leading_system(&messages) {
                        self.report(&path, ContextWithSystemEvent::NAME, "Handler removed the leading system message; the request has no prompt or initial tool declarations. Keep it at index 0 or replace a dropped prefix with getCurrentSystemMessage().".into());
                    }
                }
                Err(error) => {
                    messages = event.messages;
                    self.report(&path, ContextWithSystemEvent::NAME, error);
                }
            }
        }
        messages
    }

    pub async fn emit_before_provider_request(&self, payload: Value) -> Value {
        let ctx = self.create_context();
        let mut event = BeforeProviderRequestEvent { payload };
        for (path, handler) in self.snapshot::<BeforeProviderRequestEvent>() {
            if let Some(replacement) = self.invoke(&path, &*handler, &mut event, &ctx).await {
                event.payload = replacement;
            }
        }
        event.payload
    }

    pub async fn emit_before_provider_headers(&self, headers: ProviderHeaders) -> ProviderHeaders {
        let ctx = self.create_context();
        let mut event = BeforeProviderHeadersEvent { headers };
        for (path, handler) in self.snapshot::<BeforeProviderHeadersEvent>() {
            self.invoke(&path, &*handler, &mut event, &ctx).await;
        }
        event.headers
    }

    pub async fn emit_before_agent_start(
        &self,
        trigger: BeforeAgentStartTrigger,
        options: SystemPromptOptions,
        render: SystemPromptRenderer,
    ) -> BeforeAgentStartCombinedResult {
        let prompt = PromptView {
            options: Arc::new(RwLock::new(options)),
            render,
        };
        let mut ctx = self.create_context();
        ctx.prompt = Some(prompt.clone());
        let mut messages = Vec::new();
        for (path, handler) in self.snapshot::<BeforeAgentStartEvent>() {
            let mut event = BeforeAgentStartEvent {
                trigger: trigger.clone(),
                prompt: prompt.clone(),
            };
            if let Some(result) = self.invoke(&path, &*handler, &mut event, &ctx).await {
                messages.extend(result.message);
                if let Some(replacement) = result.system_prompt {
                    prompt.options.write().force_system_prompt = Some(replacement);
                }
            }
        }
        let system_prompt_options = prompt.options.read().clone();
        BeforeAgentStartCombinedResult {
            messages,
            system_prompt_options,
        }
    }

    pub async fn emit_resources_discover(
        &self,
        event: ResourcesDiscoverEvent,
    ) -> DiscoveredResources {
        let ctx = self.create_context();
        let mut resources = DiscoveredResources::default();
        for (extension_path, handler) in self.snapshot::<ResourcesDiscoverEvent>() {
            let mut event = ResourcesDiscoverEvent {
                cwd: event.cwd.clone(),
                reason: event.reason,
            };
            if let Some(result) = self
                .invoke(&extension_path, &*handler, &mut event, &ctx)
                .await
            {
                let source = |path| ExtensionResourcePath {
                    path,
                    extension_path: extension_path.clone(),
                };
                resources
                    .skill_paths
                    .extend(result.skill_paths.into_iter().map(source));
                resources
                    .prompt_paths
                    .extend(result.prompt_paths.into_iter().map(source));
                resources
                    .theme_paths
                    .extend(result.theme_paths.into_iter().map(source));
            }
        }
        resources
    }

    pub async fn emit_input(&self, mut event: InputEvent) -> InputEventResult {
        let ctx = self.create_context();
        let initial_text = event.text.clone();
        let initial_images = event.images.clone();
        for (path, handler) in self.snapshot::<InputEvent>() {
            let mut current_event = event.clone();
            match self
                .invoke(&path, &*handler, &mut current_event, &ctx)
                .await
            {
                Some(InputEventResult::Handled) => return InputEventResult::Handled,
                Some(InputEventResult::Transform { text, images }) => {
                    event.text = text;
                    event.images = images.or(event.images);
                }
                _ => {}
            }
        }
        let same_images = match (&initial_images, &event.images) {
            (Some(before), Some(after)) => Arc::ptr_eq(before, after),
            (None, None) => true,
            _ => false,
        };
        if event.text != initial_text || !same_images {
            InputEventResult::Transform {
                text: event.text,
                images: event.images,
            }
        } else {
            InputEventResult::Continue
        }
    }
}

fn restore_system_head(messages: &[AgentMessage]) -> Option<AgentMessage> {
    let mut head = current_system_message(messages)?;
    head["timestamp"] = messages
        .iter()
        .filter(|message| message["role"] == "system")
        .find_map(|message| {
            message
                .get("timestamp")
                .filter(|timestamp| !timestamp.is_null())
        })
        .cloned()
        .unwrap_or_else(|| Value::from(0));
    Some(AgentMessage::new(head))
}

fn same_messages(left: &[AgentMessage], right: &[AgentMessage]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(left, right)| std::ptr::eq(&**left, &**right))
}

fn has_leading_system(messages: &[AgentMessage]) -> bool {
    messages
        .first()
        .is_some_and(|message| message["role"] == "system")
}

impl UserBashEventResult {
    pub fn from_value(value: &Value, operations: Option<BashOperations>) -> ExtensionResult<Self> {
        fn parse(value: &Value, operations: Option<BashOperations>) -> Option<UserBashEventResult> {
            let candidate = value.as_object()?;
            match (candidate.get("operations"), candidate.get("result")) {
                (Some(Value::Object(_)), None) => operations.map(UserBashEventResult::Operations),
                (None, Some(Value::Object(result))) => {
                    let exit_code = Some(result.get("exitCode")?.as_f64()?);
                    let full_output_path = match result.get("fullOutputPath") {
                        Some(path) => Some(PathBuf::from(path.as_str()?)),
                        None => None,
                    };
                    let full_output_error = match result.get("fullOutputError") {
                        Some(error) => Some(error.as_str()?.to_owned()),
                        None => None,
                    };
                    Some(UserBashEventResult::Result(BashResult {
                        output: result.get("output")?.as_str()?.to_owned(),
                        exit_code,
                        cancelled: result.get("cancelled")?.as_bool()?,
                        truncated: result.get("truncated")?.as_bool()?,
                        full_output_path,
                        full_output_error,
                    }))
                }
                _ => None,
            }
        }
        parse(value, operations).ok_or_else(|| "Invalid user_bash handler result: return undefined for local execution or exactly one valid { operations } or { result } object".into())
    }
}
