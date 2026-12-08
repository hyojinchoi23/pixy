use std::{path::PathBuf, sync::Arc};

use futures::future::BoxFuture;
use pixy_agent::types::{AgentEvent, AgentMessage};
use pixy_ai::{
    types::{Content, ImageContent, InputContent, Message, TextContent, UserMessage},
    utils::event_stream::now_ms,
};
use serde::Deserialize;
use serde_json::Value;

use crate::{
    core::{
        agent_session::{
            convert::from_value,
            hooks::{Boundary, custom_message_value},
        },
        extensions::{
            AgentBeforeSettleEvent, BeforeAgentStartTrigger, CustomMessage, ExtensionError,
            InputEvent, InputEventResult, InputSource, MessageContent, MessageDelivery,
            SendMessageOptions, SendUserMessageOptions, StreamingBehavior, SystemPromptOptions,
            SystemPromptRenderer,
        },
        host_context::HOST_CONTEXT_ROLE,
        prompt_templates::expand_prompt_template,
        skills::Skill,
        source_info::{SyntheticSourceOptions, create_synthetic_source_info},
        system_prompt::{
            ContextFile, NormalizedBuildSystemPromptOptions, build_normalized_system_prompt,
        },
        virtual_models::{get_branch_selection, is_virtual_model},
    },
    utils::{
        frontmatter::strip_frontmatter,
        image_convert::decode_base64_lenient,
        image_process::{ProcessImageOptions, ProcessImageResult, process_image},
    },
};

use super::{
    convert::from_core,
    session::{AgentSession, Inner},
    types::{
        AgentSessionEvent, LoopRequest, PromptDisposition, PromptOptions, QueuedInputDisposition,
    },
};

pub type SessionResult<T> = Result<T, String>;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExtensionSkill {
    name: String,
    description: String,
    file_path: PathBuf,
    base_dir: PathBuf,
    #[serde(default)]
    disable_model_invocation: bool,
}

const COMPACTION_IN_PROGRESS: &str = "Cannot submit a prompt while compaction is in progress. Wait for compaction to finish and retry.";

const RETIRED: &str = "This session has been replaced.";

const NOT_QUEUEABLE: &str = "Agent is already processing. Specify streamingBehavior ('steer' or 'followUp') to queue the message.";

fn preflight(options: &PromptOptions, disposition: PromptDisposition) {
    if let Some(callback) = &options.preflight_result {
        callback(disposition);
    }
}

fn user_message(text: &str, images: &[ImageContent]) -> AgentMessage {
    let mut blocks = vec![InputContent::Text(TextContent::from(text))];
    blocks.extend(images.iter().cloned().map(InputContent::Image));
    AgentMessage::Llm(Message::User(Arc::new(UserMessage {
        content: Content::Blocks(blocks),
        timestamp: now_ms(),
        host_context: false,
    })))
}

struct PreflightGuard {
    inner: Arc<Inner>,
    held: bool,
}

impl PreflightGuard {
    fn reserve(inner: &Arc<Inner>) -> SessionResult<Self> {
        {
            let mut state = inner.state.lock();
            if state.retired {
                return Err(RETIRED.to_owned());
            }
            if state.manual_compaction_cancel.is_some() || state.branch_summary_cancel.is_some() {
                return Err(COMPACTION_IN_PROGRESS.to_owned());
            }
            state.prompt_preflight_count += 1;
        }
        Ok(Self {
            inner: inner.clone(),
            held: true,
        })
    }

    fn release(&mut self) {
        if std::mem::take(&mut self.held) {
            self.inner.state.lock().prompt_preflight_count -= 1;
            self.inner.resolve_idle_wait_if_idle();
        }
    }

    fn promote_to_run(&mut self) -> SessionResult<bool> {
        if !self.held {
            return Ok(false);
        }
        let promoted = {
            let mut state = self.inner.state.lock();
            if state.retired {
                return Err(RETIRED.to_owned());
            }
            state.prompt_preflight_count -= 1;
            if state.is_agent_run_active {
                false
            } else {
                state.is_agent_run_active = true;
                state.agent_run_abort_requested = false;
                true
            }
        };
        self.held = false;
        if !promoted {
            self.inner.resolve_idle_wait_if_idle();
        }
        Ok(promoted)
    }
}

impl Drop for PreflightGuard {
    fn drop(&mut self) {
        self.release();
    }
}

struct RunStartGuard {
    inner: Arc<Inner>,
    armed: bool,
}

impl Drop for RunStartGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        {
            let mut state = self.inner.state.lock();
            state.is_agent_run_active = false;
            state.is_emitting_agent_settled = false;
            state.is_before_settle = false;
            state.run_system_prompt_options = None;
            state.first_request_prompt_date = None;
        }
        self.inner.resolve_idle_wait_if_idle();
    }
}

impl AgentSession {
    pub(crate) fn is_extension_command(&self, text: &str) -> bool {
        text.strip_prefix('/').is_some_and(|rest| {
            self.inner
                .runner()
                .get_command(rest.split(' ').next().unwrap_or_default())
                .is_some()
        })
    }

    pub fn prompt<'a>(
        &'a self,
        text: &'a str,
        options: PromptOptions,
    ) -> BoxFuture<'a, SessionResult<()>> {
        Box::pin(self.prompt_impl(text, options))
    }

    async fn prompt_impl(&self, text: &str, options: PromptOptions) -> SessionResult<()> {
        let inner = &self.inner;
        {
            let mut state = inner.state.lock();
            if state.retired {
                return Err(RETIRED.to_owned());
            }
            if state.is_emitting_agent_settled {
                let text = text.to_owned();
                state
                    .deferred_settled_actions
                    .push(Box::new(move |session| {
                        Box::pin(async move {
                            let _ = session.prompt(&text, options).await;
                        })
                    }));
                return Ok(());
            }
        }
        let expand = options.expand_prompt_templates.unwrap_or(true);
        if expand && text.starts_with('/') && inner.try_execute_extension_command(text).await {
            preflight(&options, PromptDisposition::Handled);
            return Ok(());
        }

        let mut preflight_guard = PreflightGuard::reserve(inner)?;
        let prepared = match inner.prepare_prompt(text, &options).await {
            Ok(Some(prepared)) => prepared,
            Ok(None) => return Ok(()),
            Err(error) => return Err(error),
        };
        if self.is_streaming() {
            preflight_guard.release();
            return inner.queue_prompt(prepared.0, prepared.1, &options);
        }
        if let Err(error) = inner.validate_model_and_auth().await {
            preflight_guard.release();
            return Err(error);
        }
        if !preflight_guard.promote_to_run()? {
            return inner.queue_prompt(prepared.0, prepared.1, &options);
        }
        let started = options.clone();
        inner
            .start_run(
                BeforeAgentStartTrigger::User {
                    prompt: prepared.0,
                    images: prepared.1,
                },
                Some(Box::new(move || {
                    preflight(&started, PromptDisposition::Started)
                })),
            )
            .await
    }

    pub async fn send_user_message(
        &self,
        content: MessageContent,
        options: SendUserMessageOptions,
    ) -> SessionResult<()> {
        let (text, images) = match content {
            MessageContent::Text(text) => (text, None),
            MessageContent::Blocks(blocks) => {
                let mut texts = Vec::new();
                let mut images = Vec::new();
                for block in blocks {
                    match block {
                        InputContent::Text(text) => texts.push(text.text),
                        InputContent::Image(image) => images.push(image),
                    }
                }
                (texts.join("\n"), (!images.is_empty()).then_some(images))
            }
        };
        self.prompt(
            &text,
            PromptOptions {
                expand_prompt_templates: Some(options.expand_prompt_templates.unwrap_or(false)),
                images,
                streaming_behavior: options.deliver_as,
                source: Some(InputSource::Extension),
                preflight_result: None,
            },
        )
        .await
    }

    pub async fn steer(
        &self,
        text: &str,
        images: Option<Vec<ImageContent>>,
        source: Option<InputSource>,
    ) -> SessionResult<QueuedInputDisposition> {
        self.inner
            .queue_user_input(text, images, StreamingBehavior::Steer, source)
            .await
    }

    pub async fn follow_up(
        &self,
        text: &str,
        images: Option<Vec<ImageContent>>,
        source: Option<InputSource>,
    ) -> SessionResult<QueuedInputDisposition> {
        self.inner
            .queue_user_input(text, images, StreamingBehavior::FollowUp, source)
            .await
    }

    pub fn clear_queue(&self) -> (Vec<String>, Vec<String>) {
        let (steering, follow_up) = {
            let mut state = self.inner.state.lock();
            (
                std::mem::take(&mut state.steering_messages),
                std::mem::take(&mut state.follow_up_messages),
            )
        };
        self.inner.agent.clear_all_queues();
        self.inner.emit_queue_update();
        (steering, follow_up)
    }

    pub fn pending_message_count(&self) -> usize {
        let state = self.inner.state.lock();
        state.steering_messages.len() + state.follow_up_messages.len()
    }

    pub fn get_steering_messages(&self) -> Vec<String> {
        self.inner.state.lock().steering_messages.clone()
    }

    pub fn get_follow_up_messages(&self) -> Vec<String> {
        self.inner.state.lock().follow_up_messages.clone()
    }

    pub fn send_custom_message(
        &self,
        message: CustomMessage,
        options: SendMessageOptions,
    ) -> BoxFuture<'_, SessionResult<()>> {
        Box::pin(self.send_custom_message_impl(message, options))
    }

    async fn send_custom_message_impl(
        &self,
        message: CustomMessage,
        options: SendMessageOptions,
    ) -> SessionResult<()> {
        let inner = &self.inner;
        if options.deliver_as == Some(MessageDelivery::NextTurn) {
            inner.state.lock().pending_next_turn_messages.push(message);
            return Ok(());
        }
        let streaming = self.is_streaming();
        if streaming && options.trigger_turn != Some(false) {
            let value = from_value(custom_message_value(&message).into_value());
            if let Some(value) = value {
                if options.deliver_as == Some(MessageDelivery::FollowUp) {
                    inner.agent.follow_up(value);
                } else {
                    inner.agent.steer(value);
                }
            }
            return Ok(());
        }
        if options.trigger_turn == Some(true) {
            {
                let mut state = inner.state.lock();
                if state.is_emitting_agent_settled {
                    state
                        .deferred_settled_actions
                        .push(Box::new(move |session| {
                            Box::pin(async move {
                                let _ = session.send_custom_message(message, options).await;
                            })
                        }));
                    return Ok(());
                }
            }
            let Some(trigger) = from_value(custom_message_value(&message).into_value()) else {
                return Ok(());
            };
            let trigger = BeforeAgentStartTrigger::Custom {
                message: super::convert::to_core(&trigger),
            };
            if !inner.begin_run() {
                if let Some(value) = from_value(custom_message_value(&message).into_value()) {
                    inner.agent.steer(value);
                }
                return Ok(());
            }
            return inner.start_run(trigger, None).await;
        }
        if streaming {
            inner.state.lock().pending_custom_messages.push(message);
        } else {
            inner.append_custom_message(&message);
        }
        Ok(())
    }
}

impl Inner {
    pub(super) fn begin_run(&self) -> bool {
        let mut state = self.state.lock();
        if state.is_agent_run_active {
            return false;
        }
        state.is_agent_run_active = true;
        state.agent_run_abort_requested = false;
        true
    }

    async fn try_execute_extension_command(self: &Arc<Self>, text: &str) -> bool {
        let (name, args) = match text.find(' ') {
            Some(index) => (&text[1..index], &text[index + 1..]),
            None => (&text[1..], ""),
        };
        let Some(command) = self.runner().get_command(name) else {
            return false;
        };
        let runner = self.runner();
        let ctx = runner.create_command_context();
        let listener = self.state.lock().extension_error_listener.clone();
        let handler = command.command.options.handler.clone();
        if let Err(error) = handler((args.to_owned(), ctx)).await {
            let error = ExtensionError {
                extension_path: PathBuf::from(format!("command:{name}")),
                event: "command".into(),
                error,
            };
            let origin_listener = listener.filter(|listener| {
                let state = self.state.lock();
                state.retired
                    || state
                        .extension_error_listener
                        .as_ref()
                        .is_some_and(|current| !Arc::ptr_eq(listener, current))
            });
            if let Some(listener) = origin_listener {
                listener(&error);
            } else {
                runner.emit_error(error);
            }
        }
        true
    }

    async fn run_input_handlers(
        &self,
        text: String,
        images: Option<Vec<ImageContent>>,
        source: InputSource,
        streaming_behavior: Option<StreamingBehavior>,
    ) -> Option<(String, Option<Vec<ImageContent>>)> {
        if !self.runner().has_handlers::<InputEvent>() {
            return Some((text, images));
        }
        let result = self
            .runner()
            .emit_input(InputEvent {
                text: text.clone(),
                images: images.clone().map(Arc::new),
                source,
                streaming_behavior,
            })
            .await;
        match result {
            InputEventResult::Handled => None,
            InputEventResult::Transform {
                text,
                images: transformed,
            } => Some((text, transformed.map(|images| (*images).clone()).or(images))),
            InputEventResult::Continue => Some((text, images)),
        }
    }

    fn expand_skill_command(&self, text: &str) -> String {
        let Some(rest) = text.strip_prefix("/skill:") else {
            return text.to_owned();
        };
        let (name, args) = match rest.find(' ') {
            Some(index) => (&rest[..index], rest[index + 1..].trim()),
            None => (rest, ""),
        };
        let skill = self
            .resource_loader
            .lock()
            .get_skills()
            .skills
            .into_iter()
            .find(|skill| skill.name == name);
        let Some(skill) = skill else {
            return text.to_owned();
        };
        let body = std::fs::read_to_string(&skill.file_path)
            .map_err(|error| error.to_string())
            .and_then(|content| strip_frontmatter(&content).map_err(|error| error.to_string()));
        match body {
            Ok(body) => {
                let block = format!(
                    "<skill name=\"{}\" location=\"{}\">\nReferences are relative to {}.\n\n{}\n</skill>",
                    skill.name,
                    skill.file_path.display(),
                    skill.base_dir.display(),
                    body.trim()
                );
                if args.is_empty() {
                    block
                } else {
                    format!("{block}\n\n{args}")
                }
            }
            Err(error) => {
                self.runner().emit_error(ExtensionError {
                    extension_path: skill.file_path.clone(),
                    event: "skill_expansion".into(),
                    error,
                });
                text.to_owned()
            }
        }
    }

    fn expand_templates(&self, text: &str) -> String {
        let prompts = self.resource_loader.lock().get_prompts().prompts;
        expand_prompt_template(text, &prompts)
    }

    async fn prepare_prompt(
        &self,
        text: &str,
        options: &PromptOptions,
    ) -> SessionResult<Option<(String, Option<Vec<ImageContent>>)>> {
        let streaming = self.state.lock().is_agent_run_active;
        let processed = self
            .run_input_handlers(
                text.to_owned(),
                options.images.clone(),
                options.source.unwrap_or(InputSource::Interactive),
                if streaming {
                    options.streaming_behavior
                } else {
                    None
                },
            )
            .await;
        let Some((current_text, images)) = processed else {
            preflight(options, PromptDisposition::Handled);
            return Ok(None);
        };
        let mut expanded = current_text;
        if options.expand_prompt_templates.unwrap_or(true) {
            expanded = self.expand_skill_command(&expanded);
            expanded = self.expand_templates(&expanded);
        }
        Ok(Some((expanded, images)))
    }

    async fn validate_model_and_auth(&self) -> SessionResult<()> {
        let Some(model) = self.current_model() else {
            return Err(self.no_model_message());
        };
        if self.check_auth(&model.provider).await {
            return Ok(());
        }
        let is_oauth = self.model_runtime.lock().is_using_oauth(&model.provider);
        if is_oauth {
            return Err(format!(
                "Authentication failed for \"{provider}\". Credentials may have expired or network is unavailable. Run '/login {provider}' to re-authenticate.",
                provider = model.provider
            ));
        }
        Err(self.no_api_key_message(&model.provider))
    }

    fn queue_prompt(
        &self,
        text: String,
        images: Option<Vec<ImageContent>>,
        options: &PromptOptions,
    ) -> SessionResult<()> {
        let Some(behavior) = options.streaming_behavior else {
            return Err(NOT_QUEUEABLE.to_owned());
        };
        match behavior {
            StreamingBehavior::FollowUp => self.queue_follow_up(&text, images.as_deref()),
            StreamingBehavior::Steer => self.queue_steer(&text, images.as_deref()),
        }
        preflight(options, PromptDisposition::Queued);
        Ok(())
    }

    fn queued_user_message(&self, text: &str, images: Option<&[ImageContent]>) -> AgentMessage {
        let images = images.unwrap_or_default();
        let message = user_message(text, images);
        if !images.is_empty()
            && let Some(ptr) = super::convert::message_ptr(&message)
        {
            self.state.lock().queued_image_messages.insert(ptr);
        }
        message
    }

    fn queue_steer(&self, text: &str, images: Option<&[ImageContent]>) {
        self.state.lock().steering_messages.push(text.to_owned());
        self.emit_queue_update();
        self.agent.steer(self.queued_user_message(text, images));
    }

    fn queue_follow_up(&self, text: &str, images: Option<&[ImageContent]>) {
        self.state.lock().follow_up_messages.push(text.to_owned());
        self.emit_queue_update();
        self.agent.follow_up(self.queued_user_message(text, images));
    }

    pub(super) async fn normalize_queued_message(
        &self,
        message: &AgentMessage,
    ) -> Option<AgentMessage> {
        let ptr = super::convert::message_ptr(message)?;
        if !self.state.lock().queued_image_messages.remove(&ptr) {
            return None;
        }
        let AgentMessage::Llm(Message::User(user)) = message else {
            return None;
        };
        let Content::Blocks(blocks) = &user.content else {
            return None;
        };
        let (InputContent::Text(first), rest) = blocks.split_first()? else {
            return None;
        };
        let images: Vec<ImageContent> = rest
            .iter()
            .filter_map(|block| match block {
                InputContent::Image(image) => Some(image.clone()),
                InputContent::Text(_) => None,
            })
            .collect();
        let (normalized, hints) = self.normalize_prompt_images(Some(images)).await;
        let text = if hints.is_empty() {
            first.text.clone()
        } else {
            format!("{}\n\n{}", first.text, hints.join("\n"))
        };
        let mut content = vec![InputContent::Text(TextContent::from(text.as_str()))];
        content.extend(
            rest.iter()
                .filter(|block| !matches!(block, InputContent::Image(_)))
                .cloned(),
        );
        content.extend(normalized.into_iter().map(InputContent::Image));
        let replacement = AgentMessage::Llm(Message::User(Arc::new(UserMessage {
            content: Content::Blocks(content),
            timestamp: user.timestamp,
            host_context: false,
        })));
        self.state
            .lock()
            .normalized_queued_messages
            .insert(ptr, replacement.clone());
        Some(replacement)
    }

    async fn queue_user_input(
        &self,
        text: &str,
        images: Option<Vec<ImageContent>>,
        behavior: StreamingBehavior,
        source: Option<InputSource>,
    ) -> SessionResult<QueuedInputDisposition> {
        if let Some(rest) = text.strip_prefix('/') {
            let name = rest.split(' ').next().unwrap_or_default();
            if self.runner().get_command(name).is_some() {
                return Err(format!(
                    "Extension command \"/{name}\" cannot be queued. Use prompt() or execute the command when not streaming."
                ));
            }
        }
        let streaming = self.state.lock().is_agent_run_active;
        let processed = self
            .run_input_handlers(
                text.to_owned(),
                images,
                source.unwrap_or(InputSource::Interactive),
                streaming.then_some(behavior),
            )
            .await;
        let Some((text, images)) = processed else {
            return Ok(QueuedInputDisposition::Handled);
        };
        if self.state.lock().retired {
            return Err(RETIRED.to_owned());
        }
        let expanded = self.expand_templates(&self.expand_skill_command(&text));
        match behavior {
            StreamingBehavior::Steer => self.queue_steer(&expanded, images.as_deref()),
            StreamingBehavior::FollowUp => self.queue_follow_up(&expanded, images.as_deref()),
        }
        Ok(QueuedInputDisposition::Queued)
    }

    pub(super) fn append_custom_message(&self, message: &CustomMessage) {
        let appended = self.session_manager.lock().append_custom_message_entry(
            &message.custom_type,
            serde_json::to_value(&message.content).unwrap_or(Value::Null),
            message.display,
            message.details.clone(),
        );
        if appended.is_err() {
            return;
        }
        self.refresh_finalized_context();
        if let Some(value) = from_value(custom_message_value(message).into_value()) {
            self.emit(AgentSessionEvent::MessageStart {
                message: value.clone(),
            });
            self.emit(AgentSessionEvent::MessageEnd { message: value });
        }
    }

    pub(super) fn flush_pending_custom_messages(&self) {
        let pending = std::mem::take(&mut self.state.lock().pending_custom_messages);
        for message in &pending {
            self.append_custom_message(message);
        }
    }

    async fn normalize_prompt_images(
        &self,
        images: Option<Vec<ImageContent>>,
    ) -> (Vec<ImageContent>, Vec<String>) {
        let mut normalized = Vec::new();
        let mut hints = Vec::new();
        let options = ProcessImageOptions {
            auto_resize_images: Some(self.settings.lock().get_image_auto_resize()),
            resize_options: self.limits_resize_options(),
        };
        for image in images.unwrap_or_default() {
            let bytes = decode_base64_lenient(&image.data);
            match process_image(&bytes, &image.mime_type, Some(&options)).await {
                ProcessImageResult::Ok {
                    data,
                    mime_type,
                    hints: image_hints,
                } => {
                    normalized.push(ImageContent { data, mime_type });
                    hints.extend(image_hints);
                }
                ProcessImageResult::Failed { message } => hints.push(message),
            }
        }
        (normalized, hints)
    }

    fn extension_prompt_options(
        &self,
        options: &NormalizedBuildSystemPromptOptions,
    ) -> SystemPromptOptions {
        SystemPromptOptions {
            custom_prompt: options.custom_prompt.clone(),
            force_system_prompt: options.force_system_prompt.clone(),
            selected_tools: options.selected_tools.clone(),
            hidden_tools: options.hidden_tools.clone(),
            tool_snippets: options.tool_snippets.clone(),
            tool_guidelines: options.tool_guidelines.clone(),
            prompt_guidelines: options.prompt_guidelines.clone(),
            append_system_prompt: options.append_system_prompt.clone(),
            sections: options.sections.clone(),
            cwd: PathBuf::from(&options.cwd),
            context_files: options
                .context_files
                .iter()
                .map(|file| crate::core::extensions::ContextFile {
                    path: PathBuf::from(&file.path),
                    content: file.content.clone(),
                })
                .collect(),
            skills: options
                .skills
                .iter()
                .map(|skill| {
                    serde_json::json!({
                        "name": skill.name,
                        "description": skill.description,
                        "filePath": skill.file_path,
                        "baseDir": skill.base_dir,
                        "disableModelInvocation": skill.disable_model_invocation,
                    })
                })
                .collect(),
        }
    }

    pub(super) fn merge_extension_prompt_options(
        base: &NormalizedBuildSystemPromptOptions,
        edited: SystemPromptOptions,
    ) -> NormalizedBuildSystemPromptOptions {
        let skills = edited
            .skills
            .iter()
            .filter_map(|value| ExtensionSkill::deserialize(value).ok())
            .map(|skill| {
                let source_info = base
                    .skills
                    .iter()
                    .find(|existing| existing.file_path == skill.file_path)
                    .map_or_else(
                        || {
                            create_synthetic_source_info(
                                &skill.file_path,
                                SyntheticSourceOptions {
                                    source: "extension".to_owned(),
                                    base_dir: Some(skill.base_dir.clone()),
                                    ..Default::default()
                                },
                            )
                        },
                        |existing| existing.source_info.clone(),
                    );
                Skill {
                    name: skill.name,
                    description: skill.description,
                    file_path: skill.file_path,
                    base_dir: skill.base_dir,
                    source_info,
                    disable_model_invocation: skill.disable_model_invocation,
                }
            })
            .collect();
        NormalizedBuildSystemPromptOptions {
            host_context: base.host_context,
            custom_prompt: edited.custom_prompt,
            force_system_prompt: edited.force_system_prompt,
            selected_tools: edited.selected_tools,
            hidden_tools: edited.hidden_tools,
            tool_snippets: edited.tool_snippets,
            tool_guidelines: edited.tool_guidelines,
            prompt_guidelines: edited.prompt_guidelines,
            append_system_prompt: edited.append_system_prompt,
            sections: edited.sections,
            cwd: base.cwd.clone(),
            context_files: edited
                .context_files
                .into_iter()
                .map(|file| ContextFile {
                    path: file.path.to_string_lossy().into_owned(),
                    content: file.content,
                })
                .collect(),
            skills,
            docs: base.docs.clone(),
        }
    }

    pub(super) fn public_prompt_options(&self) -> SystemPromptOptions {
        let base = self.state.lock().base_system_prompt_options.clone();
        match base {
            Some(base) => self.extension_prompt_options(&base),
            None => SystemPromptOptions::for_cwd(&self.cwd),
        }
    }

    pub(super) fn apply_public_prompt_options(&self, edited: SystemPromptOptions) {
        let mut state = self.state.lock();
        if let Some(base) = state.base_system_prompt_options.take() {
            state.base_system_prompt_options =
                Some(Inner::merge_extension_prompt_options(&base, edited));
        }
    }

    async fn prepare_run(
        self: &Arc<Self>,
        trigger: BeforeAgentStartTrigger,
    ) -> SessionResult<Vec<AgentMessage>> {
        if let Some(last_assistant) = self.find_last_assistant_message() {
            self.check_compaction(&last_assistant, false).await;
        }
        let Some(mut base) = self.state.lock().base_system_prompt_options.clone() else {
            return Err("System prompt options are not initialised".to_owned());
        };
        if !base.host_context {
            let is_host_context = |message: &Value| {
                message["role"] == HOST_CONTEXT_ROLE && message["sections"].is_object()
            };
            base.host_context = self
                .session_manager
                .lock()
                .build_context_entries()
                .iter()
                .any(|entry| match entry["type"].as_str() {
                    Some("message") => is_host_context(&entry["message"]),
                    Some("compaction") => entry["hostContext"]
                        .as_array()
                        .is_some_and(|messages| messages.iter().any(is_host_context)),
                    _ => false,
                });
        }
        let selected_before = base.selected_tools.clone();
        let render_base = base.clone();
        let date = self.environment.prompt_date();
        let render: SystemPromptRenderer = Arc::new(move |edited: &SystemPromptOptions| {
            let merged = Inner::merge_extension_prompt_options(&render_base, edited.clone());
            build_normalized_system_prompt(&merged, date).unwrap_or_default()
        });
        let result = self
            .runner()
            .emit_before_agent_start(
                trigger.clone(),
                self.extension_prompt_options(&base),
                render,
            )
            .await;
        let edited = result.system_prompt_options;
        let change_selected_tools = edited.selected_tools != selected_before;
        let mut options = Inner::merge_extension_prompt_options(&base, edited);

        let mut messages: Vec<AgentMessage> = Vec::new();
        match &trigger {
            BeforeAgentStartTrigger::Custom { message } => {
                if let Some(message) = from_core(message) {
                    messages.push(message);
                }
            }
            BeforeAgentStartTrigger::User { prompt, images } => {
                let (images, hints) = self.normalize_prompt_images(images.clone()).await;
                let text = if hints.is_empty() {
                    prompt.clone()
                } else {
                    format!("{prompt}\n\n{}", hints.join("\n"))
                };
                messages.push(user_message(&text, &images));
            }
        }
        let next_turn = std::mem::take(&mut self.state.lock().pending_next_turn_messages);
        for message in next_turn.iter().chain(result.messages.iter()) {
            if let Some(value) = from_value(custom_message_value(message).into_value()) {
                messages.push(value);
            }
        }
        let update = self.prepare_prompt_and_tool_loadout(
            &mut options,
            change_selected_tools,
            None,
            Some(date),
        )?;
        let mut head = Vec::from_iter(update);
        if options.host_context {
            let history = self
                .session_manager
                .lock()
                .build_session_projection()
                .messages;
            head.extend(self.host_context_updates(&options, &history, date)?);
        }
        {
            let mut state = self.state.lock();
            state.run_system_prompt_options = Some(options);
        }
        head.append(&mut messages);
        Ok(head)
    }

    pub(super) async fn start_run(
        self: &Arc<Self>,
        trigger: BeforeAgentStartTrigger,
        on_started: Option<Box<dyn FnOnce() + Send>>,
    ) -> SessionResult<()> {
        let mut run_guard = RunStartGuard {
            inner: self.clone(),
            armed: true,
        };
        let messages = match self.prepare_run(trigger).await {
            Ok(messages) => messages,
            Err(error) => {
                self.state.lock().is_agent_run_active = false;
                self.flush_pending_bash_messages();
                self.flush_pending_custom_messages();
                self.resolve_idle_wait_if_idle();
                return Err(error);
            }
        };
        self.flush_pending_bash_messages();
        self.flush_pending_custom_messages();
        if let Some(on_started) = on_started {
            on_started();
        }
        self.state.lock().failed_response = None;
        self.record_selection();
        self.state.lock().pending_tool_names.clear();

        let result = self.run_loop(messages).await;

        if self.abort_requested() {
            self.finish_cancelled_retry();
        }
        {
            let mut state = self.state.lock();
            state.run_system_prompt_options = None;
            state.first_request_prompt_date = None;
            state.failed_response = None;
        }
        self.flush_pending_bash_messages();
        self.flush_pending_custom_messages();
        self.emit_agent_settled().await;
        run_guard.armed = false;
        result.map_err(|error| error.message)
    }

    fn current_driver(&self) -> Arc<dyn super::types::AgentLoopDriver> {
        let registered = self.runner().get_agent_loop();
        let mut state = self.state.lock();
        if let Some(next) = state.next_agent_loop.take() {
            state.host_agent_loop = Some(next);
        }
        state
            .host_agent_loop
            .clone()
            .or(registered)
            .unwrap_or_else(|| Arc::new(super::types::DefaultAgentLoop))
    }

    async fn drive(
        self: &Arc<Self>,
        prompts: Option<Vec<AgentMessage>>,
    ) -> Result<(), pixy_ai::types::StreamError> {
        let driver = self.current_driver();
        let weak = Arc::downgrade(self);
        let emit: pixy_agent::types::AsyncCallback<
            AgentEvent,
            Result<(), pixy_ai::types::StreamError>,
        > = Arc::new(move |event| {
            let weak = weak.clone();
            Box::pin(async move {
                match weak.upgrade() {
                    Some(inner) => inner.handle_agent_event(event).await,
                    None => Ok(()),
                }
            })
        });
        driver
            .run(LoopRequest {
                agent: self.agent.clone(),
                prompts,
                emit,
            })
            .await
    }

    fn abort_requested(&self) -> bool {
        self.state.lock().agent_run_abort_requested
    }

    async fn run_loop(
        self: &Arc<Self>,
        messages: Vec<AgentMessage>,
    ) -> Result<(), pixy_ai::types::StreamError> {
        self.drive(Some(messages)).await?;
        while !self.abort_requested() {
            if self.handle_post_agent_run().await? {
                if self.abort_requested() {
                    break;
                }
                self.drive(None).await?;
                continue;
            }
            if self.abort_requested() || !self.run_before_settle_boundary().await {
                break;
            }
            if self.abort_requested() {
                break;
            }
            self.drive(None).await?;
        }
        Ok(())
    }

    async fn handle_post_agent_run(self: &Arc<Self>) -> Result<bool, pixy_ai::types::StreamError> {
        let message = self.state.lock().last_assistant_message.take();
        if self.abort_requested() {
            self.finish_cancelled_retry();
            return Ok(false);
        }
        let Some(message) = message else {
            return Ok(self.agent.has_queued_messages());
        };

        if self.is_retryable_error(&message)
            && self
                .prepare_retry(&message)
                .await
                .map_err(pixy_ai::types::StreamError::new)?
        {
            if self.abort_requested() {
                self.finish_cancelled_retry();
            }
            self.state.lock().failed_response = Some(message.clone());
            return Ok(!self.abort_requested());
        }
        if self.abort_requested() {
            self.finish_cancelled_retry();
            return Ok(false);
        }

        let failed_attempt = {
            let mut state = self.state.lock();
            if message.stop_reason == pixy_ai::types::StopReason::Error && state.retry_attempt > 0 {
                Some(std::mem::take(&mut state.retry_attempt))
            } else {
                None
            }
        };
        if let Some(attempt) = failed_attempt {
            self.emit(AgentSessionEvent::AutoRetryEnd {
                success: false,
                attempt,
                final_error: message.error_message.clone(),
            });
        }

        if self.check_compaction(&message, true).await {
            return Ok(!self.abort_requested());
        }

        Ok(!self.abort_requested() && self.agent.has_queued_messages())
    }

    async fn run_before_settle_boundary(self: &Arc<Self>) -> bool {
        use crate::core::extensions::BoundaryProposal;
        if !self.runner().has_handlers::<AgentBeforeSettleEvent>() {
            return self.agent.has_queued_messages();
        }
        let outcome = {
            let mut state = self.state.lock();
            state.is_before_settle = true;
            state.abort_during_before_settle = false;
            state.last_activity_outcome
        };
        let base = AgentBeforeSettleEvent {
            proposal: BoundaryProposal::default(),
            outcome,
        };
        let inner = self.clone();
        let dispatched = self
            .runner()
            .emit_boundary(base, move |drafts| {
                let inner = inner.clone();
                let drafts = drafts.to_vec();
                Box::pin(
                    async move { inner.build_boundary_context(&drafts, Boundary::BeforeSettle) },
                )
            })
            .await;
        let should_continue = match dispatched {
            Ok(dispatched) => {
                self.commit_boundary_drafts(&dispatched.proposal.entries);
                self.flush_pending_custom_messages();
                let final_context = self.build_boundary_context(&[], Boundary::BeforeSettle);
                if self.state.lock().abort_during_before_settle {
                    false
                } else {
                    let proposed = dispatched.proposal.should_continue;
                    let wants = proposed || self.agent.has_queued_messages();
                    let can = final_context
                        .map(|context| context.can_continue)
                        .unwrap_or(false);
                    if wants && !can {
                        if proposed {
                            self.report_invalid_boundary_continuation("agent_before_settle");
                        }
                        false
                    } else {
                        wants
                    }
                }
            }
            Err(_) => false,
        };
        self.state.lock().is_before_settle = false;
        should_continue
    }

    pub(super) fn record_selection(&self) {
        let branch = self.session_manager.lock().get_branch(None);
        self.record_model_selection(&branch);
        self.record_thinking_level(&branch);
    }

    fn record_model_selection(&self, branch: &[crate::core::session_manager::SessionEntry]) {
        let Some(model) = self.current_model() else {
            return;
        };
        let lookup = |provider: &str, model_id: &str| {
            self.model_runtime
                .lock()
                .get_model(provider, model_id)
                .map(|configured| configured.model.clone())
        };
        let Some((provider, model_id)) = get_branch_selection(branch, &lookup) else {
            return;
        };
        if provider == model.provider && model_id == model.id {
            return;
        }
        let recorded_is_virtual =
            lookup(&provider, &model_id).is_some_and(|recorded| is_virtual_model(&recorded.api));
        if !is_virtual_model(&model.api) && !recorded_is_virtual {
            return;
        }
        let _ = self
            .session_manager
            .lock()
            .append_model_change(&model.provider, &model.id);
    }

    fn record_thinking_level(&self, branch: &[crate::core::session_manager::SessionEntry]) {
        let Some(model) = self.current_model() else {
            return;
        };
        let Some(recorded) = branch
            .iter()
            .rev()
            .find(|entry| entry["type"] == "thinking_level_change")
        else {
            return;
        };
        let Some(recorded_level) = recorded["thinkingLevel"]
            .as_str()
            .and_then(super::types::parse_thinking_level)
        else {
            return;
        };
        let available = pixy_ai::models::get_supported_thinking_levels(&model);
        let effective = if available.contains(&recorded_level) {
            recorded_level
        } else {
            self.clamp_thinking_level(recorded_level)
        };
        let current = self.agent.state().thinking_level;
        if effective != current {
            let _ = self
                .session_manager
                .lock()
                .append_thinking_level_change(super::types::thinking_level_name(current));
        }
    }
}
