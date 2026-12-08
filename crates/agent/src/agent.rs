use std::{
    collections::{BTreeMap, VecDeque},
    ops::Bound::{Excluded, Unbounded},
    sync::{Arc, Mutex, MutexGuard, Weak},
};

use pixy_ai::{
    types::{
        AssistantContent, AssistantMessage, Content, ImageContent, InputContent, Message, Model,
        SimpleStreamOptions, StopReason, StreamError, TextContent, TranscriptContext, UserMessage,
    },
    utils::{
        event_stream::now_ms,
        get_system_message_text,
        transcript::{normalize_context, resolve_transcript},
    },
};
use tokio::sync::watch;

use crate::{
    agent_loop::{AgentEventSink, run_agent_loop, run_agent_loop_continue},
    stream_fn::DefaultStreamFn,
    types::*,
};

#[derive(Default)]
pub struct AgentInitialState {
    pub system_prompt: Option<String>,
    pub model: Option<Arc<Model>>,
    pub thinking_level: Option<ThinkingLevel>,
    pub tools: Vec<Arc<AgentTool>>,
    pub messages: Vec<AgentMessage>,
}

pub type AgentListener = AsyncCallback<(AgentEvent, CancellationToken), Result<(), StreamError>>;
pub type LegacyPrepareNextTurn =
    AsyncCallback<Option<CancellationToken>, Result<Option<AgentLoopTurnUpdate>, StreamError>>;

#[derive(Clone, Default)]
pub struct AgentOptions {
    pub initial_state: Option<Arc<AgentInitialState>>,
    pub stream_fn: Option<StreamFn>,
    pub default_stream_fn: DefaultStreamFn,
    pub stream_options: SimpleStreamOptions,
    pub hooks: AgentLoopHooks,
    pub prepare_next_turn: Option<LegacyPrepareNextTurn>,
    pub steering_mode: QueueMode,
    pub follow_up_mode: QueueMode,
    pub tool_execution: ToolExecutionMode,
    pub disable_attribution: bool,
}

#[derive(Clone)]
pub struct Agent(Arc<Mutex<Inner>>);

#[derive(Clone)]
pub struct WeakAgent(std::sync::Weak<Mutex<Inner>>);

impl WeakAgent {
    pub fn upgrade(&self) -> Option<Agent> {
        self.0.upgrade().map(Agent)
    }
}

struct Inner {
    state: AgentState,
    tools_owned: bool,
    published: Vec<Weak<Mutex<PublishedMessages>>>,
    model_selected: bool,
    options: AgentOptions,
    stream: StreamFn,
    listeners: BTreeMap<u64, AgentListener>,
    next_listener: u64,
    steering: Queue,
    follow_up: Queue,
    active: Option<ActiveRun>,
}

pub struct AgentToolOwner(Agent);

impl AgentToolOwner {
    pub fn tool_names(&self) -> Vec<String> {
        self.0
            .inner()
            .state
            .tools
            .iter()
            .map(|tool| tool.declaration().name.clone())
            .collect()
    }

    pub fn set_tools(&self, tools: Vec<Arc<AgentTool>>) {
        self.0.inner().state.tools = tools;
    }
}

pub struct PublishedHistory {
    agent: Agent,
    published: Arc<Mutex<PublishedMessages>>,
}

enum PublishedMessages {
    Live(usize),
    Preserved(Vec<AgentMessage>),
}

impl PublishedMessages {
    fn messages<'a>(&'a self, live: &'a [AgentMessage]) -> &'a [AgentMessage] {
        match self {
            Self::Live(len) => &live[..*len],
            Self::Preserved(messages) => messages,
        }
    }
}

impl PublishedHistory {
    pub fn capture(&self) -> Vec<AgentMessage> {
        let inner = self.agent.inner();
        lock_published(&self.published)
            .messages(&inner.state.messages)
            .to_vec()
    }

    pub fn append(&self, message: AgentMessage) {
        let inner = self.agent.inner();
        let mut published = lock_published(&self.published);
        let live = &inner.state.messages;
        match &mut *published {
            PublishedMessages::Live(len)
                if live
                    .get(*len)
                    .is_some_and(|next| same_message(next, &message)) =>
            {
                *len += 1;
            }
            PublishedMessages::Preserved(messages) => messages.push(message),
            PublishedMessages::Live(len) => {
                let mut messages = live[..*len].to_vec();
                messages.push(message);
                *published = PublishedMessages::Preserved(messages);
            }
        }
    }

    pub fn replace(&self, messages: Vec<AgentMessage>) {
        let inner = self.agent.inner();
        let mut published = lock_published(&self.published);
        *published = if matches_prefix(&inner.state.messages, &messages) {
            PublishedMessages::Live(messages.len())
        } else {
            PublishedMessages::Preserved(messages)
        };
    }

    pub fn replacement(&self) -> Option<Vec<AgentMessage>> {
        let inner = self.agent.inner();
        if inner.active.is_some() {
            return None;
        }
        let mut published = lock_published(&self.published);
        let live = &inner.state.messages;
        let previous = published.messages(live);
        if previous.len() == live.len()
            && (matches!(*published, PublishedMessages::Live(_)) || matches_prefix(live, previous))
        {
            *published = PublishedMessages::Live(live.len());
            return None;
        }
        Some(live.to_vec())
    }
}

fn lock_published(published: &Mutex<PublishedMessages>) -> MutexGuard<'_, PublishedMessages> {
    published
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn same_message(left: &AgentMessage, right: &AgentMessage) -> bool {
    left.is_same_message(right)
        || serde_json::to_value(left)
            .is_ok_and(|left| serde_json::to_value(right).is_ok_and(|right| left == right))
}

fn matches_prefix(live: &[AgentMessage], prefix: &[AgentMessage]) -> bool {
    live.get(..prefix.len()).is_some_and(|head| {
        head.iter()
            .zip(prefix)
            .all(|(live, published)| same_message(live, published))
    })
}

fn freeze_message(message: &mut AgentMessage) {
    if let AgentMessage::Partial(partial) = message {
        *message = Message::Assistant(Arc::new(partial.read(Clone::clone))).into();
    }
}

impl Inner {
    fn set_messages(&mut self, mut messages: Vec<AgentMessage>) {
        let mut histories = self.published.iter().filter_map(Weak::upgrade).peekable();
        if histories.peek().is_some() {
            messages.iter_mut().for_each(freeze_message);
        }
        while let Some(history) = histories.next() {
            let mut published = lock_published(&history);
            let previous = published.messages(&self.state.messages);
            if matches_prefix(&messages, previous) {
                *published = PublishedMessages::Live(previous.len());
            } else if let PublishedMessages::Live(len) = *published {
                let previous = if histories.peek().is_none() {
                    let mut previous = std::mem::take(&mut self.state.messages);
                    previous.truncate(len);
                    previous
                } else {
                    previous.to_vec()
                };
                *published = PublishedMessages::Preserved(previous);
            }
        }
        self.state.messages = messages;
    }
}

#[derive(Default)]
struct Queue {
    messages: VecDeque<AgentMessage>,
    mode: QueueMode,
}

impl Queue {
    fn count(&self) -> usize {
        match self.mode {
            QueueMode::All => self.messages.len(),
            QueueMode::OneAtATime => self.messages.len().min(1),
        }
    }

    fn drain(&mut self) -> Vec<AgentMessage> {
        self.messages.drain(..self.count()).collect()
    }

    fn peek(&self) -> Vec<AgentMessage> {
        self.messages.iter().take(self.count()).cloned().collect()
    }
}

struct ActiveRun {
    signal: CancellationToken,
    idle: watch::Sender<bool>,
}

struct RunGuard {
    agent: Agent,
    settled: bool,
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        let mut inner = self.agent.inner();
        inner.state.is_streaming = false;
        inner.state.streaming_message = None;
        inner.state.pending_tool_calls.clear();
        if let Some(run) = inner.active.take() {
            if !self.settled {
                run.signal.cancel();
            }
            run.idle.send_replace(true);
        }
    }
}

pub enum PromptInput {
    Text(String, Vec<ImageContent>),
    Messages(Vec<AgentMessage>),
}

impl From<&str> for PromptInput {
    fn from(text: &str) -> Self {
        Self::from(text.to_owned())
    }
}

impl From<String> for PromptInput {
    fn from(text: String) -> Self {
        Self::Text(text, Vec::new())
    }
}

impl From<AgentMessage> for PromptInput {
    fn from(message: AgentMessage) -> Self {
        Self::Messages(vec![message])
    }
}

impl From<Vec<AgentMessage>> for PromptInput {
    fn from(messages: Vec<AgentMessage>) -> Self {
        Self::Messages(messages)
    }
}

impl Agent {
    pub fn new(mut options: AgentOptions) -> Result<Self, StreamError> {
        let stream = match &options.stream_fn {
            Some(stream) => stream.clone(),
            None => options.default_stream_fn.get_default_stream_fn()?,
        };
        let initial = options.initial_state.take().unwrap_or_default();
        let mut messages = initial.messages.clone();
        if !messages.first().is_some_and(AgentMessage::is_system) {
            let baseline = normalize_context(pixy_ai::types::Context {
                messages: Vec::new(),
                system_prompt: initial.system_prompt.clone(),
                tools: initial
                    .tools
                    .iter()
                    .map(|tool| tool.declaration().clone())
                    .collect(),
            });
            messages.splice(..0, baseline.messages.into_iter().map(AgentMessage::from));
        }

        let state = AgentState {
            model: initial
                .model
                .clone()
                .unwrap_or_else(|| Arc::new(unknown_model())),
            thinking_level: initial.thinking_level.unwrap_or(ThinkingLevel::Off),
            tools: initial.tools.clone(),
            messages,
            is_streaming: false,
            streaming_message: None,
            pending_tool_calls: Default::default(),
            error_message: None,
        };
        Ok(Self(Arc::new(Mutex::new(Inner {
            state,
            tools_owned: false,
            published: Vec::new(),
            model_selected: initial.model.is_some(),
            stream,
            steering: Queue {
                mode: options.steering_mode,
                ..Default::default()
            },
            follow_up: Queue {
                mode: options.follow_up_mode,
                ..Default::default()
            },
            options,
            listeners: BTreeMap::new(),
            next_listener: 0,
            active: None,
        }))))
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn downgrade(&self) -> WeakAgent {
        WeakAgent(Arc::downgrade(&self.0))
    }

    pub fn state(&self) -> AgentState {
        self.inner().state.clone()
    }

    pub fn selected_model(&self) -> Option<Arc<Model>> {
        let inner = self.inner();
        inner.model_selected.then(|| inner.state.model.clone())
    }

    pub fn set_model(&self, model: Arc<Model>) {
        let mut inner = self.inner();
        inner.state.model = model;
        inner.model_selected = true;
    }

    pub fn replace_selected_model(&self, expected: &Arc<Model>, model: Arc<Model>) -> bool {
        let mut inner = self.inner();
        if !inner.model_selected || !Arc::ptr_eq(&inner.state.model, expected) {
            return false;
        }
        inner.state.model = model;
        true
    }

    pub fn set_thinking_level(&self, level: ThinkingLevel) {
        self.inner().state.thinking_level = level;
    }

    pub fn claim_tools(&self) -> Option<AgentToolOwner> {
        let mut inner = self.inner();
        if inner.tools_owned {
            return None;
        }
        inner.tools_owned = true;
        Some(AgentToolOwner(self.clone()))
    }

    pub fn set_tools(&self, tools: Vec<Arc<AgentTool>>) -> bool {
        let mut inner = self.inner();
        if inner.tools_owned {
            return false;
        }
        inner.state.tools = tools;
        true
    }

    pub fn message_count(&self) -> usize {
        self.inner().state.messages.len()
    }

    pub fn messages(&self) -> Vec<AgentMessage> {
        self.inner().state.messages.clone()
    }

    pub fn thinking_level(&self) -> ThinkingLevel {
        self.inner().state.thinking_level
    }

    pub fn start_published_history(&self) -> PublishedHistory {
        let mut inner = self.inner();
        inner.state.messages.iter_mut().for_each(freeze_message);
        let published = Arc::new(Mutex::new(PublishedMessages::Live(
            inner.state.messages.len(),
        )));
        inner
            .published
            .retain(|history| history.strong_count() != 0);
        inner.published.push(Arc::downgrade(&published));
        PublishedHistory {
            agent: self.clone(),
            published,
        }
    }

    pub fn set_messages(&self, messages: Vec<AgentMessage>) {
        self.inner().set_messages(messages);
    }

    pub fn replace_message(&self, target: &AgentMessage, mut replacement: AgentMessage) -> bool {
        let mut inner = self.inner();
        let Some(index) = inner
            .state
            .messages
            .iter()
            .rposition(|message| message.is_same_message(target))
        else {
            return false;
        };
        for history in inner.published.iter().filter_map(Weak::upgrade) {
            let mut published = lock_published(&history);
            if let PublishedMessages::Live(len) = *published
                && index < len
            {
                *published = PublishedMessages::Preserved(inner.state.messages[..len].to_vec());
            }
            freeze_message(&mut replacement);
        }
        inner.state.messages[index] = replacement;
        true
    }

    pub fn stream_fn(&self) -> StreamFn {
        self.inner().stream.clone()
    }

    pub fn set_stream_fn(&self, stream_fn: StreamFn) {
        let mut inner = self.inner();
        inner.options.stream_fn = Some(stream_fn.clone());
        inner.stream = stream_fn;
    }

    pub fn update_options(&self, update: impl FnOnce(&mut AgentOptions)) {
        let mut inner = self.inner();
        update(&mut inner.options);
        if let Some(stream) = inner.options.stream_fn.clone() {
            inner.stream = stream;
        }
    }

    pub fn system_prompt(&self) -> String {
        replay_system(&self.inner().state.messages)
            .as_deref()
            .map_or_else(String::new, get_system_message_text)
    }

    pub fn subscribe(&self, listener: AgentListener) -> impl Fn() + use<> {
        let mut inner = self.inner();
        let id = match inner
            .listeners
            .iter()
            .find(|(_, current)| Arc::ptr_eq(current, &listener))
        {
            Some((&id, _)) => id,
            None => {
                let id = inner.next_listener;
                inner.next_listener += 1;
                inner.listeners.insert(id, listener);
                id
            }
        };
        let weak = Arc::downgrade(&self.0);
        move || {
            if let Some(inner) = weak.upgrade() {
                inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .listeners
                    .remove(&id);
            }
        }
    }

    pub fn steering_mode(&self) -> QueueMode {
        self.inner().steering.mode
    }

    pub fn set_steering_mode(&self, mode: QueueMode) {
        self.inner().steering.mode = mode;
    }

    pub fn follow_up_mode(&self) -> QueueMode {
        self.inner().follow_up.mode
    }

    pub fn set_follow_up_mode(&self, mode: QueueMode) {
        self.inner().follow_up.mode = mode;
    }

    pub fn steer(&self, message: AgentMessage) {
        self.inner().steering.messages.push_back(message);
    }

    pub fn follow_up(&self, message: AgentMessage) {
        self.inner().follow_up.messages.push_back(message);
    }

    pub fn clear_steering_queue(&self) {
        self.inner().steering.messages.clear();
    }

    pub fn clear_follow_up_queue(&self) {
        self.inner().follow_up.messages.clear();
    }

    pub fn clear_all_queues(&self) {
        let mut inner = self.inner();
        inner.steering.messages.clear();
        inner.follow_up.messages.clear();
    }

    pub fn has_queued_messages(&self) -> bool {
        let inner = self.inner();
        !(inner.steering.messages.is_empty() && inner.follow_up.messages.is_empty())
    }

    pub fn peek_queued_messages(&self) -> Vec<AgentMessage> {
        let inner = self.inner();
        if inner.steering.messages.is_empty() {
            inner.follow_up.peek()
        } else {
            inner.steering.peek()
        }
    }

    pub fn signal(&self) -> Option<CancellationToken> {
        self.inner().active.as_ref().map(|run| run.signal.clone())
    }

    pub fn abort(&self) {
        if let Some(signal) = self.signal() {
            signal.cancel();
        }
    }

    pub async fn wait_for_idle(&self) {
        let idle = self.inner().active.as_ref().map(|run| run.idle.subscribe());
        if let Some(mut idle) = idle {
            let _ = idle.wait_for(|idle| *idle).await;
        }
    }

    pub fn reset(&self) -> Result<(), StreamError> {
        let mut inner = self.inner();
        if inner.active.is_some() {
            return Err(StreamError::new(
                "Agent is already processing. Wait for completion before resetting.",
            ));
        }
        let messages = replay_system(&inner.state.messages)
            .into_iter()
            .map(|message| Message::System(message).into())
            .collect();
        inner.set_messages(messages);
        inner.state.is_streaming = false;
        inner.state.streaming_message = None;
        inner.state.pending_tool_calls.clear();
        inner.state.error_message = None;
        inner.steering.messages.clear();
        inner.follow_up.messages.clear();
        Ok(())
    }

    pub async fn prompt(&self, input: impl Into<PromptInput>) -> Result<(), StreamError> {
        self.run(Some(input.into())).await
    }

    pub async fn r#continue(&self) -> Result<(), StreamError> {
        self.run(None).await
    }

    async fn run(&self, input: Option<PromptInput>) -> Result<(), StreamError> {
        let (prompts, context, config, signal, stream, mut guard) = {
            let mut inner = self.inner();
            let is_prompt = input.is_some();
            if inner.active.is_some() {
                return Err(StreamError::new(if is_prompt {
                    "Agent is already processing a prompt. Use steer() or followUp() to queue messages, or wait for completion."
                } else {
                    "Agent is already processing. Wait for completion before continuing."
                }));
            }

            let mut skip_steering = false;
            let prompts = match input {
                Some(prompt) => Some(prompt_messages(prompt)),
                None if inner.state.messages.iter().all(AgentMessage::is_system) => {
                    return Err(StreamError::new("No messages to continue from"));
                }
                None if inner
                    .state
                    .messages
                    .last()
                    .is_some_and(AgentMessage::is_assistant) =>
                {
                    let steering = inner.steering.drain();
                    skip_steering = !steering.is_empty();
                    let queued = if skip_steering {
                        steering
                    } else {
                        inner.follow_up.drain()
                    };
                    if queued.is_empty() {
                        return Err(StreamError::new(
                            "Cannot continue from message role: assistant",
                        ));
                    }
                    Some(queued)
                }
                None => None,
            };

            let signal = CancellationToken::new();
            let (idle, _) = watch::channel(false);
            inner.active = Some(ActiveRun {
                signal: signal.clone(),
                idle,
            });
            inner.state.is_streaming = true;
            inner.state.streaming_message = None;
            inner.state.error_message = None;
            let context = AgentContext {
                messages: inner.state.messages.clone(),
                tools: Some(inner.state.tools.clone()),
            };
            let config = self.loop_config(&inner, skip_steering);
            (
                prompts,
                context,
                config,
                signal,
                inner.stream.clone(),
                RunGuard {
                    agent: self.clone(),
                    settled: false,
                },
            )
        };
        let agent = self.clone();
        let emit: AgentEventSink = Arc::new(move |event| {
            let agent = agent.clone();
            Box::pin(async move { agent.process(event).await })
        });
        let result = match prompts {
            Some(messages) => {
                run_agent_loop(
                    messages,
                    context,
                    config,
                    emit,
                    Some(signal.clone()),
                    Some(stream),
                )
                .await
            }
            None => {
                run_agent_loop_continue(context, config, emit, Some(signal.clone()), Some(stream))
                    .await
            }
        };
        let result = match result {
            Ok(_) => Ok(()),
            Err(error) => self.handle_failure(error, signal.is_cancelled()).await,
        };
        guard.settled = true;
        result
    }

    fn loop_config(&self, inner: &Inner, skip_initial_steering: bool) -> AgentLoopConfig {
        let mut config = AgentLoopConfig::new(inner.state.model.clone());
        config.options = inner.options.stream_options.clone();
        config.options.reasoning = (inner.state.thinking_level != ThinkingLevel::Off)
            .then_some(inner.state.thinking_level);
        config
            .options
            .stream
            .transport
            .get_or_insert_with(|| "auto".into());
        config.tool_execution = inner.options.tool_execution;
        config.disable_attribution = inner.options.disable_attribution;
        config.hooks = inner.options.hooks.clone();

        let agent = self.clone();
        let skip_steering = Mutex::new(skip_initial_steering);
        config.hooks.get_steering_messages = Some(Arc::new(move |()| {
            let skip = std::mem::take(
                &mut *skip_steering
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
            let messages = if skip {
                Vec::new()
            } else {
                agent.inner().steering.drain()
            };
            Box::pin(async { Ok(messages) })
        }));
        let agent = self.clone();
        config.hooks.get_follow_up_messages = Some(Arc::new(move |()| {
            let messages = agent.inner().follow_up.drain();
            Box::pin(async { Ok(messages) })
        }));
        if config.hooks.prepare_next_turn.is_some() || inner.options.prepare_next_turn.is_some() {
            let agent = self.clone();
            config.hooks.prepare_next_turn = Some(Arc::new(move |(context, signal)| {
                let (with_context, legacy) = {
                    let inner = agent.inner();
                    (
                        inner.options.hooks.prepare_next_turn.clone(),
                        inner.options.prepare_next_turn.clone(),
                    )
                };
                Box::pin(async move {
                    match (with_context, legacy) {
                        (Some(hook), _) => hook((context, signal)).await,
                        (None, Some(hook)) => hook(signal).await,
                        _ => Ok(None),
                    }
                })
            }));
        }
        config
    }

    async fn handle_failure(&self, error: StreamError, aborted: bool) -> Result<(), StreamError> {
        let model = self.inner().state.model.clone();
        let message = AgentMessage::from(Arc::new(AssistantMessage {
            content: vec![AssistantContent::Text(TextContent::from(""))],
            api: model.api.clone(),
            provider: model.provider.clone(),
            model: model.id.clone(),
            usage: Default::default(),
            stop_reason: if aborted {
                StopReason::Aborted
            } else {
                StopReason::Error
            },
            timestamp: now_ms(),
            response_model: None,
            response_id: None,
            raw_stop_reason: None,
            error_message: Some(error.message),
            error_info: error.error_info,
            duration_ms: None,
            metadata: Default::default(),
        }));
        self.process(AgentEvent::MessageStart {
            message: message.clone(),
        })
        .await?;
        self.process(AgentEvent::MessageEnd {
            message: message.clone(),
        })
        .await?;
        self.process(AgentEvent::TurnEnd {
            message: message.clone(),
            tool_results: Vec::new(),
        })
        .await?;
        self.process(AgentEvent::AgentEnd {
            messages: vec![message],
        })
        .await
    }

    async fn process(&self, mut event: AgentEvent) -> Result<(), StreamError> {
        let signal = {
            let mut inner = self.inner();
            let Inner {
                state, published, ..
            } = &mut *inner;
            match &mut event {
                AgentEvent::MessageStart { message }
                | AgentEvent::MessageUpdate { message, .. } => {
                    state.streaming_message = Some(message.clone());
                }
                AgentEvent::MessageEnd { message } => {
                    state.streaming_message = None;
                    if published.iter().any(|history| history.strong_count() != 0) {
                        freeze_message(message);
                    }
                    state.messages.push(message.clone());
                }
                AgentEvent::ToolExecutionStart { tool_call_id, .. } => {
                    state.pending_tool_calls.insert(tool_call_id.clone());
                }
                AgentEvent::ToolExecutionEnd { tool_call_id, .. } => {
                    state.pending_tool_calls.remove(tool_call_id);
                }
                AgentEvent::TurnEnd { message, .. } => {
                    if let Some(Message::Assistant(message)) = message.as_llm()
                        && let Some(error) = message
                            .error_message
                            .as_ref()
                            .filter(|error| !error.is_empty())
                    {
                        state.error_message = Some(error.clone());
                    }
                }
                AgentEvent::AgentEnd { .. } => state.streaming_message = None,
                _ => {}
            }
            inner
                .active
                .as_ref()
                .map(|run| run.signal.clone())
                .ok_or_else(|| StreamError::new("Agent listener invoked outside active run"))?
        };

        let mut last = Unbounded;
        loop {
            let entry = self
                .inner()
                .listeners
                .range((last, Unbounded))
                .next()
                .map(|(&id, listener)| (id, listener.clone()));
            let Some((id, listener)) = entry else { break };
            listener((event.clone(), signal.clone())).await?;
            last = Excluded(id);
        }
        Ok(())
    }
}

fn replay_system(messages: &[AgentMessage]) -> Option<Arc<pixy_ai::types::SystemMessage>> {
    let messages = messages
        .iter()
        .filter_map(|message| match message.as_llm() {
            Some(system @ Message::System(_)) => Some(system.clone()),
            _ => None,
        })
        .collect();
    match resolve_transcript(TranscriptContext { messages }, false)
        .messages
        .into_iter()
        .next()
    {
        Some(Message::System(message)) => Some(message),
        _ => None,
    }
}

fn prompt_messages(input: PromptInput) -> Vec<AgentMessage> {
    match input {
        PromptInput::Messages(messages) => messages,
        PromptInput::Text(text, images) => {
            let mut content = vec![InputContent::Text(TextContent {
                text,
                text_signature: None,
            })];
            content.extend(images.into_iter().map(InputContent::Image));
            vec![
                Message::User(Arc::new(UserMessage {
                    content: Content::Blocks(content),
                    timestamp: now_ms(),
                    host_context: false,
                }))
                .into(),
            ]
        }
    }
}

fn unknown_model() -> Model {
    Model {
        id: "unknown".into(),
        name: "unknown".into(),
        api: "unknown".into(),
        provider: "unknown".into(),
        base_url: String::new(),
        input: Vec::new(),
        reasoning: false,
        cost: Default::default(),
        context_window: 0,
        max_tokens: 0,
        headers: Default::default(),
        compat: None,
        thinking_level_map: Default::default(),
        sampling_params: Default::default(),
        sampling_params_by_thinking_level: Default::default(),
        model_type: None,
        input_limits: None,
        prompt_cache: None,
    }
}
