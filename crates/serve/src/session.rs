//! One hosted session: its RPC loop, its buffered events and the clients attached to it.

use std::{
    collections::{HashMap, VecDeque},
    fmt::Write as _,
    io::{self, Write},
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc as thread_channel,
    },
    time::{SystemTime, UNIX_EPOCH},
};

use futures::future::BoxFuture;
use parking_lot::Mutex;
use pixy_core::{
    core::{
        agent_session::{AgentSession, AgentSessionEvent, thinking_level_name},
        agent_session_runtime::{ConversationChanged, ConversationKey},
        agent_session_services::{AgentSessionRuntimeDiagnostic, RuntimeDiagnosticKind},
        session_environment::SessionEnvironment,
    },
    modes::{
        json_event::{
            AssistantDelta, AssistantUpdate, SessionEventSnapshot, is_snapshot_assistant,
        },
        print_mode::{PrintModeProcess, ShutdownSignal},
        rpc::{
            rpc_mode::{
                EncodedHostedEvent, HostedRpc, HostedSnapshot, PublishedHistory, RpcCommand,
                RpcRequest, conversation_failure, encode_hosted_event, rpc_session_state,
            },
            rpc_types::{AgentMessage, HostedQueue, RpcStatePatch, RpcUiQuestion, RpcUiResolution},
        },
    },
    utils::{
        platform::HostPlatform,
        shell::{DetachedChildTracker, SystemProcessControl},
    },
};
use serde_json::{Map, Value, json};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::protocol;

pub(crate) enum Output {
    Control(Arc<str>, Option<Arc<OwnedSemaphorePermit>>),
    Confirmed(Arc<str>, oneshot::Sender<()>),
    Event {
        line: WireLine,
        gap: Option<String>,
        slot: OwnedSemaphorePermit,
        subscription: CancellationToken,
    },
}

pub(crate) enum WireLine {
    Plain(Arc<str>),
    Event {
        body: Arc<EventBody>,
        key: Option<Arc<str>>,
    },
}

impl WireLine {
    pub(crate) fn parts(&self) -> [&str; 3] {
        match self {
            Self::Plain(line) => [line, "", ""],
            Self::Event { body, key } => match (body.key_offset, key) {
                (Some(offset), Some(key)) => [&body.line[..offset], key, &body.line[offset + 1..]],
                _ => [&body.line, "", ""],
            },
        }
    }
}

#[derive(Clone)]
pub struct Client {
    pub id: u64,
    pub(crate) out: mpsc::UnboundedSender<Output>,
    pub(crate) event_slots: Arc<Semaphore>,
    pub(crate) response_slots: Arc<Semaphore>,
    pub(crate) ui_response_slots: Arc<Semaphore>,
    pub(crate) response_slot: Option<Arc<OwnedSemaphorePermit>>,
    pub kick: CancellationToken,
}

impl Client {
    pub fn is_gone(&self) -> bool {
        self.kick.is_cancelled()
    }

    pub(crate) fn reserve_response(&self, answers_open_question: bool) -> Option<Self> {
        let slot = match self.response_slots.clone().try_acquire_owned() {
            Ok(slot) => slot,
            Err(_) if answers_open_question => {
                self.ui_response_slots.clone().try_acquire_owned().ok()?
            }
            Err(_) => return None,
        };
        Some(Self {
            response_slot: Some(Arc::new(slot)),
            ..self.clone()
        })
    }

    pub fn send_line(&self, line: Arc<str>) {
        if !self.is_gone() {
            let _ = self
                .out
                .send(Output::Control(line, self.response_slot.clone()));
        }
    }

    pub fn send(&self, value: &Value) {
        self.send_line(Arc::from(protocol::encode(value)));
    }

    pub(crate) fn send_confirmed(&self, value: &Value) -> oneshot::Receiver<()> {
        let (written, receipt) = oneshot::channel();
        let _ = self.out.send(Output::Confirmed(
            Arc::from(protocol::encode(value)),
            written,
        ));
        receipt
    }
}

struct Pending {
    client: Client,
    id: Option<Value>,
    command: RpcCommand,
}

impl Pending {
    fn restore_id(&self, wire: &mut Map<String, Value>) {
        match &self.id {
            Some(id) => {
                wire.insert("id".into(), id.clone());
            }
            None => {
                wire.swap_remove("id");
            }
        }
    }
}

struct Attachment {
    client: Client,
    next_seq: u64,
    ready: watch::Sender<()>,
    lifetime: DropGuard,
}

struct KeyRun {
    last_seq: u64,
    key: Option<Arc<str>>,
}

pub(crate) struct EventBody {
    line: String,
    key_offset: Option<usize>,
}

struct EncodedEvent {
    body: EventBody,
    key: Option<Arc<str>>,
}

struct State {
    conversation: Option<Conversation>,
    next_seq: u64,
    capacity: usize,
    buffer: VecDeque<(u64, Arc<EventBody>)>,
    key_runs: VecDeque<KeyRun>,
    attached: HashMap<u64, Attachment>,
    pending: HashMap<String, Pending>,
    exit_code: Option<i32>,
}

impl State {
    fn history(&self, key: &ConversationKey) -> Option<&PublishedHistory> {
        self.conversation
            .as_ref()
            .filter(|conversation| &conversation.key == key)
            .and_then(|conversation| conversation.history.as_ref())
    }
}

pub type BeforeAcceptance =
    Arc<dyn Fn(&Map<String, Value>) -> Option<BoxFuture<'static, ()>> + Send + Sync>;

pub type BeforeSnapshotResponse = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

pub(crate) struct Conversation {
    key: ConversationKey,
    cwd: PathBuf,
    session_file: Value,
    settings: Map<String, Value>,
    is_streaming: bool,
    history: Option<PublishedHistory>,
    assistant: Option<Value>,
    tools: Vec<Value>,
    queue: Option<HostedQueue>,
    open_ui_requests: HashMap<String, Arc<RpcUiQuestion>>,
}

impl Conversation {
    pub(crate) fn new(key: ConversationKey, session: &AgentSession) -> Result<Self, String> {
        let settings = rpc_session_state(session)?;
        Ok(Self {
            key,
            cwd: session.session_manager().lock().get_cwd().to_owned(),
            session_file: json!(
                settings
                    .session_file
                    .as_ref()
                    .map(|path| path.to_string_lossy())
            ),
            is_streaming: settings.is_streaming,
            settings: settings.into_wire_fields(),
            history: None,
            assistant: None,
            tools: Vec::new(),
            queue: Some(HostedQueue {
                steering: session.get_steering_messages(),
                follow_up: session.get_follow_up_messages(),
            }),
            open_ui_requests: HashMap::new(),
        })
    }

    fn apply_session_event(&mut self, event: SessionEventSnapshot<'_>) {
        let event = match event {
            SessionEventSnapshot::MessageStart { assistant } => {
                if let Some(assistant) = assistant {
                    self.assistant = Some(assistant);
                }
                return;
            }
            SessionEventSnapshot::MessageUpdate(update) => {
                self.update_assistant(update);
                return;
            }
            SessionEventSnapshot::Event(event) => event,
        };
        match event {
            AgentSessionEvent::AgentStart => self.set_streaming(true),
            AgentSessionEvent::AgentSettled { .. } => {
                self.set_streaming(false);
                self.assistant = None;
                self.tools.clear();
            }
            AgentSessionEvent::MessageEnd { message } => {
                if let Some(history) = &self.history {
                    history.append(message.clone());
                }
                if is_snapshot_assistant(message) {
                    self.assistant = None;
                }
            }
            AgentSessionEvent::ToolExecutionStart {
                tool_call_id,
                tool_name,
                args,
                parent_tool_call_id,
            } => self.update_tool(
                tool_call_id,
                tool_name,
                args,
                parent_tool_call_id.as_deref(),
                None,
            ),
            AgentSessionEvent::ToolExecutionUpdate {
                tool_call_id,
                tool_name,
                args,
                partial_result,
                parent_tool_call_id,
            } => self.update_tool(
                tool_call_id,
                tool_name,
                args,
                parent_tool_call_id.as_deref(),
                Some(json!(partial_result)),
            ),
            AgentSessionEvent::ToolExecutionEnd { tool_call_id, .. } => {
                self.tools
                    .retain(|tool| tool["toolCallId"] != *tool_call_id);
            }
            AgentSessionEvent::QueueUpdate {
                steering,
                follow_up,
            } => {
                self.queue = Some(HostedQueue {
                    steering: steering.clone(),
                    follow_up: follow_up.clone(),
                });
            }
            AgentSessionEvent::CompactionStart { .. } => {
                self.settings.insert("isCompacting".into(), json!(true));
            }
            AgentSessionEvent::CompactionEnd { .. } => {
                self.settings.insert("isCompacting".into(), json!(false));
            }
            AgentSessionEvent::SessionInfoChanged { name } => {
                self.settings.insert("sessionName".into(), json!(name));
            }
            AgentSessionEvent::ThinkingLevelChanged { level } => {
                self.settings
                    .insert("thinkingLevel".into(), json!(thinking_level_name(*level)));
            }
            AgentSessionEvent::AgentEnd { .. }
            | AgentSessionEvent::TurnStart
            | AgentSessionEvent::TurnEnd { .. }
            | AgentSessionEvent::MessageStart { .. }
            | AgentSessionEvent::MessageUpdate { .. }
            | AgentSessionEvent::EntryAppended { .. }
            | AgentSessionEvent::AutoRetryStart { .. }
            | AgentSessionEvent::AutoRetryEnd { .. }
            | AgentSessionEvent::SummarizationRetryScheduled { .. }
            | AgentSessionEvent::SummarizationRetryAttemptStart { .. }
            | AgentSessionEvent::SummarizationRetryFinished
            | AgentSessionEvent::BashExecutionUpdate { .. } => {}
        }
    }

    fn set_streaming(&mut self, streaming: bool) {
        self.is_streaming = streaming;
        self.settings.insert("isStreaming".into(), json!(streaming));
    }

    fn update_tool(
        &mut self,
        id: &str,
        name: &str,
        args: &Value,
        parent_id: Option<&str>,
        partial_result: Option<Value>,
    ) {
        let mut tool = json!({"toolCallId": id, "toolName": name, "args": args});
        if let Some(parent_id) = parent_id {
            tool["parentToolCallId"] = json!(parent_id);
        }
        if let Some(result) = partial_result {
            tool["partialResult"] = result;
        }
        if let Some(previous) = self.tools.iter_mut().find(|tool| tool["toolCallId"] == id) {
            *previous = tool;
        } else {
            self.tools.push(tool);
        }
    }

    fn update_assistant(&mut self, update: AssistantUpdate<'_>) {
        let Some(assistant) = &mut self.assistant else {
            return;
        };
        assistant["usage"] = update.usage;
        enum BlockUpdate<'a> {
            Replace(Value),
            Set(&'static str, &'a str),
            Append(&'static str, &'a str),
        }
        let (index, update) = match update.delta {
            AssistantDelta::Start => return,
            AssistantDelta::Done { message, .. } | AssistantDelta::Error { error: message, .. } => {
                *assistant = message;
                return;
            }
            AssistantDelta::TextStart { content_index } => (
                content_index,
                BlockUpdate::Replace(json!({"type": "text", "text": ""})),
            ),
            AssistantDelta::ThinkingStart { content_index } => (
                content_index,
                BlockUpdate::Replace(json!({"type": "thinking", "thinking": ""})),
            ),
            AssistantDelta::ToolCallStart {
                content_index,
                id,
                tool_name,
            } => (
                content_index,
                BlockUpdate::Replace(json!({
                    "type": "toolCall", "id": id, "name": tool_name, "arguments": {}, "partialJson": "",
                })),
            ),
            AssistantDelta::ToolCallEnd {
                content_index,
                mut tool_call,
            } => {
                tool_call["type"] = json!("toolCall");
                (content_index, BlockUpdate::Replace(tool_call))
            }
            AssistantDelta::TextEnd {
                content_index,
                content,
            } => (content_index, BlockUpdate::Set("text", content)),
            AssistantDelta::ThinkingEnd {
                content_index,
                content,
            } => (content_index, BlockUpdate::Set("thinking", content)),
            AssistantDelta::TextDelta {
                content_index,
                delta,
            } => (content_index, BlockUpdate::Append("text", delta)),
            AssistantDelta::ThinkingDelta {
                content_index,
                delta,
            } => (content_index, BlockUpdate::Append("thinking", delta)),
            AssistantDelta::ToolCallDelta {
                content_index,
                delta,
            } => (content_index, BlockUpdate::Append("partialJson", delta)),
        };
        let Some(blocks) = assistant["content"].as_array_mut() else {
            return;
        };
        if blocks.len() <= index {
            blocks.resize(index + 1, Value::Null);
        }
        let block = &mut blocks[index];
        match update {
            BlockUpdate::Replace(value) => *block = value,
            BlockUpdate::Set(field, text) => block[field] = json!(text),
            BlockUpdate::Append(field, delta) => {
                let mut buffer = match block[field].take() {
                    Value::String(text) => text,
                    _ => String::new(),
                };
                buffer.push_str(delta);
                block[field] = Value::String(buffer);
            }
        }
    }

    fn snapshot(&self, seq: u64) -> HostedSnapshot {
        HostedSnapshot {
            key: self.key.clone(),
            snapshot_seq: seq,
            messages: self
                .history
                .as_ref()
                .map_or_else(Vec::new, PublishedHistory::capture),
            state: self.settings.clone(),
            is_streaming: self.is_streaming,
            assistant: self.assistant.clone(),
            tools: self.tools.clone(),
            queue: self.queue.clone(),
            pending_ui_requests: self.open_ui_requests.values().cloned().collect(),
        }
    }

    pub(crate) fn bind_history(&mut self, session: &AgentSession) {
        self.history = Some(session.start_published_history());
    }
}

const TIMING_QUEUE_CAPACITY: usize = 256;

struct TimingWriter {
    out: thread_channel::SyncSender<String>,
    dropped: Arc<AtomicU64>,
}

impl TimingWriter {
    fn submit(&self, line: String) {
        if self.out.try_send(line).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn start() -> Option<Arc<Self>> {
        let (out, lines) = thread_channel::sync_channel::<String>(TIMING_QUEUE_CAPACITY);
        let dropped = Arc::new(AtomicU64::new(0));
        let dropped_lines = dropped.clone();
        std::thread::Builder::new()
            .name("pixy-serve-timing".to_owned())
            .spawn(move || {
                for line in lines {
                    let mut stderr = io::stderr().lock();
                    let _ = writeln!(stderr, "{line}");
                    let dropped = dropped_lines.swap(0, Ordering::Relaxed);
                    if dropped > 0 {
                        let _ = writeln!(stderr, "pixy serve: timing dropped={dropped}");
                    }
                }
            })
            .ok()?;
        Some(Arc::new(Self { out, dropped }))
    }
}

fn timing_writer() -> Option<Arc<TimingWriter>> {
    static WRITER: OnceLock<Option<Arc<TimingWriter>>> = OnceLock::new();
    WRITER.get_or_init(TimingWriter::start).clone()
}

pub type TimingClock = Arc<dyn Fn() -> SystemTime + Send + Sync>;

pub struct Session {
    id: String,
    before_acceptance: Option<BeforeAcceptance>,
    before_snapshot_response: Option<BeforeSnapshotResponse>,
    input: Mutex<Option<mpsc::UnboundedSender<RpcRequest>>>,
    history_publication: Mutex<()>,
    state: Mutex<State>,
    closed: watch::Sender<Option<i32>>,
    requests: AtomicU64,
    timing: Option<(Arc<TimingWriter>, TimingClock)>,
    #[cfg(test)]
    encoded_line_address: Option<std::sync::atomic::AtomicUsize>,
}

impl Session {
    pub(crate) fn new(
        id: String,
        conversation: Option<Conversation>,
        capacity: usize,
        input: mpsc::UnboundedSender<RpcRequest>,
        timing_clock: Option<TimingClock>,
        before_acceptance: Option<BeforeAcceptance>,
        before_snapshot_response: Option<BeforeSnapshotResponse>,
    ) -> Arc<Self> {
        Arc::new(Self {
            id,
            before_acceptance,
            before_snapshot_response,
            input: Mutex::new(Some(input)),
            history_publication: Mutex::default(),
            state: Mutex::new(State {
                conversation,
                next_seq: 1,
                capacity: capacity.max(1),
                buffer: VecDeque::new(),
                key_runs: VecDeque::new(),
                attached: HashMap::new(),
                pending: HashMap::new(),
                exit_code: None,
            }),
            closed: watch::channel(None).0,
            requests: AtomicU64::new(0),
            timing: timing_clock.and_then(|clock| Some((timing_writer()?, clock))),
            #[cfg(test)]
            encoded_line_address: None,
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn cwd(&self) -> PathBuf {
        self.state
            .lock()
            .conversation
            .as_ref()
            .map(|conversation| conversation.cwd.clone())
            .unwrap_or_default()
    }

    pub(crate) fn conversation_key(&self) -> Option<ConversationKey> {
        self.state
            .lock()
            .conversation
            .as_ref()
            .map(|conversation| conversation.key.clone())
    }

    pub fn exit_code(&self) -> Option<i32> {
        self.state.lock().exit_code
    }

    pub fn summary(&self) -> Value {
        let state = self.state.lock();
        let mut summary = self.metadata(&state);
        summary["exitCode"] = json!(state.exit_code);
        summary["attached"] = json!(state.attached.len());
        summary
    }

    fn metadata(&self, state: &State) -> Value {
        let conversation = state
            .conversation
            .as_ref()
            .expect("host conversation initialized");
        let closed = state.exit_code.is_some();
        json!({
            "session": self.id,
            "key": conversation.key,
            "sessionFile": conversation.session_file,
            "cwd": conversation.cwd.to_string_lossy(),
            "title": conversation.settings.get("sessionName"),
            "state": if closed { "closed" } else { "running" },
            "lastSeq": state.next_seq - 1,
            "isStreaming": !closed && conversation.is_streaming,
            "pendingUiRequestCount": if closed { 0 } else { conversation.open_ui_requests.len() },
        })
    }

    pub fn subscribe_closed(&self) -> watch::Receiver<Option<i32>> {
        self.closed.subscribe()
    }

    pub fn is_attached(&self, client: u64) -> bool {
        self.state.lock().attached.contains_key(&client)
    }

    pub(crate) fn has_open_ui_request(&self, client: u64, request_id: &str) -> bool {
        let state = self.state.lock();
        state.exit_code.is_none()
            && state.attached.contains_key(&client)
            && state
                .conversation
                .as_ref()
                .is_some_and(|conversation| conversation.open_ui_requests.contains_key(request_id))
    }

    pub fn attach(
        self: &Arc<Self>,
        client: &Client,
        id: Option<&Value>,
        command: &str,
        since: u64,
        expected_conversation_id: Option<&str>,
    ) {
        let mut state = self.state.lock();
        if client.is_gone() {
            return;
        }
        let key = &state
            .conversation
            .as_ref()
            .expect("host conversation initialized")
            .key;
        if expected_conversation_id.is_some_and(|expected| expected != key.conversation_id) {
            client.send(&conversation_failure(
                id,
                Some(&json!(command)),
                "stale_conversation",
                "The host is now on a different conversation",
                key,
            ));
            return;
        }
        let first = state.buffer.front().map_or(state.next_seq, |(seq, _)| *seq);
        let mut data = self.metadata(&state);
        data["firstSeq"] = json!(first);
        data["gap"] = json!(since.saturating_add(1) < first);
        let next_seq = since.saturating_add(1).clamp(first, state.next_seq);
        let subscription = client.kick.child_token();
        let (ready, mut wake) = watch::channel(());
        if next_seq < state.next_seq {
            wake.mark_changed();
        }
        let subscriber = Client {
            response_slot: None,
            ..client.clone()
        };
        state.attached.insert(
            client.id,
            Attachment {
                client: subscriber.clone(),
                next_seq,
                ready,
                lifetime: subscription.clone().drop_guard(),
            },
        );
        client.send(&protocol::success(id, command, Some(data)));
        drop(state);

        let session = Arc::downgrade(self);
        tokio::spawn(async move {
            while wake.changed().await.is_ok() {
                loop {
                    let slot = tokio::select! {
                        biased;
                        () = subscription.cancelled() => return,
                        slot = subscriber.event_slots.clone().acquire_owned() => match slot {
                            Ok(slot) => slot,
                            Err(_) => return,
                        },
                    };
                    let Some(session) = session.upgrade() else {
                        return;
                    };
                    if !session.queue_next(subscriber.id, &subscription, slot) {
                        break;
                    }
                }
            }
        });
    }

    fn queue_next(
        &self,
        client: u64,
        subscription: &CancellationToken,
        slot: OwnedSemaphorePermit,
    ) -> bool {
        let mut state = self.state.lock();
        if subscription.is_cancelled() {
            return false;
        }
        let State {
            attached,
            buffer,
            key_runs,
            next_seq,
            ..
        } = &mut *state;
        let Some(attachment) = attached.get_mut(&client) else {
            return false;
        };
        let Some((first, _)) = buffer.front() else {
            return false;
        };
        let seq = attachment.next_seq.max(*first);
        let Some((_, body)) = buffer.get((seq - first) as usize) else {
            return false;
        };
        let run = &key_runs[key_runs.partition_point(|run| run.last_seq < seq)];
        let line = WireLine::Event {
            body: body.clone(),
            key: run.key.clone(),
        };
        let gap = (attachment.next_seq < *first).then(|| {
            protocol::encode(&json!({
                "type": protocol::GAP,
                "session": self.id,
                "firstSeq": first,
            }))
        });
        attachment.next_seq = seq + 1;
        let _ = attachment.client.out.send(Output::Event {
            line,
            gap,
            slot,
            subscription: subscription.clone(),
        });
        attachment.next_seq < *next_seq
    }

    pub fn detach(&self, client: u64) -> bool {
        self.state.lock().attached.remove(&client).is_some()
    }

    pub(crate) fn disconnect(&self, client: u64) {
        let mut state = self.state.lock();
        state.attached.remove(&client);
        state
            .pending
            .retain(|_, pending| pending.client.id != client);
    }

    /// Sends the command to the session's RPC loop. The command's `id` is replaced by a host id,
    /// so two clients may reuse the same id; the response gets the original back.
    pub fn forward(&self, client: &Client, mut command: RpcRequest) -> Result<(), String> {
        command.session = None;
        if self.timing.is_some() && command.command == RpcCommand::Prompt {
            self.trace("prompt_received");
        }
        let request = format!("h{}", self.requests.fetch_add(1, Ordering::Relaxed) + 1);
        let kind = command.command;
        let original = command.set_host_id(request.clone());
        let input = self.input.lock();
        let Some(input) = input.as_ref() else {
            return Err("The session is closing".to_owned());
        };
        self.state.lock().pending.insert(
            request.clone(),
            Pending {
                client: client.clone(),
                id: original,
                command: kind,
            },
        );
        input.send(command).map_err(|_| {
            self.state.lock().pending.remove(&request);
            "The session has ended".to_owned()
        })
    }

    pub fn close(&self) {
        self.input.lock().take();
    }

    fn trace(&self, event: &str) {
        let Some((timing, clock)) = &self.timing else {
            return;
        };
        let micros = clock()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_micros());
        timing.submit(format!(
            "pixy serve: timing session={} event={event} t_us={micros}",
            self.id
        ));
    }

    pub(crate) fn on_stderr(&self, text: &str) {
        self.event(Map::from_iter([
            ("type".into(), json!(protocol::STDERR)),
            ("text".into(), json!(text)),
        ]));
    }

    pub(crate) fn on_exit(&self, code: i32) {
        self.close();
        let event = self.encode_event(Map::from_iter([
            ("type".into(), json!(protocol::SESSION_CLOSED)),
            ("exitCode".into(), json!(code)),
        ]));
        let pending = {
            let _publication = self.history_publication.lock();
            let mut state = self.state.lock();
            if state.exit_code.is_some() {
                return;
            }
            state.exit_code = Some(code);
            if let Some(conversation) = &mut state.conversation {
                conversation.history = None;
                conversation.assistant = None;
                conversation.tools = Vec::new();
                conversation.queue = None;
                conversation.open_ui_requests.clear();
            }
            Self::publish_event(&mut state, event);
            std::mem::take(&mut state.pending)
        };
        for (_, pending) in pending {
            let mut wire = protocol::failure(
                pending.id.as_ref(),
                Some(&json!(pending.command.name())),
                "The session has ended",
            );
            wire["session"] = json!(self.id);
            pending.client.send(&wire);
        }
        self.closed.send_replace(Some(code));
    }

    fn publish_event(state: &mut State, mut event: EncodedEvent) {
        let seq = state.next_seq;
        state.next_seq += 1;
        event.body.line.pop();
        let _ = write!(event.body.line, ",\"seq\":{seq}}}");
        Self::publish(state, seq, event);
    }

    fn encode_event(&self, mut wire: Map<String, Value>) -> EncodedEvent {
        wire.insert("session".into(), json!(self.id));
        wire.shift_remove("seq");
        let EncodedHostedEvent { mut line, key } =
            encode_hosted_event(&wire).unwrap_or_else(|_| EncodedHostedEvent {
                line: Value::Object(wire).to_string(),
                key: None,
            });
        line.reserve_exact(",\"seq\":18446744073709551615".len());
        #[cfg(test)]
        if let Some(address) = &self.encoded_line_address {
            assert!(
                self.state.try_lock().is_some(),
                "event encoding holds the session lock"
            );
            address.store(line.as_ptr().addr(), Ordering::Relaxed);
        }
        EncodedEvent {
            body: EventBody {
                line,
                key_offset: key.as_ref().map(|(offset, _)| *offset),
            },
            key: key.map(|(_, wire)| Arc::from(wire)),
        }
    }

    fn publish(state: &mut State, seq: u64, EncodedEvent { body, key }: EncodedEvent) {
        if state.buffer.len() >= state.capacity
            && let Some((evicted, _)) = state.buffer.pop_front()
            && state
                .key_runs
                .front()
                .is_some_and(|run| run.last_seq == evicted)
        {
            state.key_runs.pop_front();
        }
        let key = if let Some(run) = state.key_runs.back_mut()
            && run.key == key
        {
            run.last_seq = seq;
            run.key.clone()
        } else {
            state.key_runs.push_back(KeyRun {
                last_seq: seq,
                key: key.clone(),
            });
            key
        };
        let body = Arc::new(body);
        state.buffer.push_back((seq, body.clone()));
        for attachment in state.attached.values_mut() {
            if attachment.client.is_gone() {
                continue;
            }
            if attachment.next_seq == seq
                && let Ok(slot) = attachment.client.event_slots.clone().try_acquire_owned()
            {
                let _ = attachment.client.out.send(Output::Event {
                    line: WireLine::Event {
                        body: body.clone(),
                        key: key.clone(),
                    },
                    gap: None,
                    slot,
                    subscription: attachment.lifetime.token().clone(),
                });
                attachment.next_seq += 1;
            } else {
                attachment.ready.send_replace(());
            }
        }
    }
}

impl HostedRpc for Session {
    fn conversation_changed(&self, change: &ConversationChanged, session: &AgentSession) {
        let Ok(mut conversation) = Conversation::new(change.current.clone(), session) else {
            self.on_stderr("Could not encode the conversation snapshot");
            return;
        };
        let Value::Object(wire) = json!({
            "type": protocol::CONVERSATION_CHANGED,
            "previous": change.previous,
            "current": change.current,
            "sessionFile": change.session_file,
            "reason": change.reason,
        }) else {
            unreachable!()
        };
        let event = self.encode_event(wire);
        let _publication = self.history_publication.lock();
        let mut state = self.state.lock();
        conversation.bind_history(session);
        state.conversation = Some(conversation);
        Self::publish_event(&mut state, event);
    }

    fn snapshot(&self) -> HostedSnapshot {
        let state = self.state.lock();
        state
            .conversation
            .as_ref()
            .expect("host conversation initialized")
            .snapshot(state.next_seq - 1)
    }

    fn state_changed(&self, key: &ConversationKey, patch: RpcStatePatch) {
        let model_changed = matches!(patch, RpcStatePatch::Model { .. });
        let fields = patch.into_wire_fields();
        let mut wire = Map::from_iter([("type".into(), json!("session_state_changed"))]);
        if model_changed {
            wire.insert("key".into(), json!(key));
        }
        wire.insert("state".into(), Value::Object(fields.clone()));
        if !model_changed {
            wire.insert("key".into(), json!(key));
        }
        let event = self.encode_event(wire);
        let mut state = self.state.lock();
        if let Some(conversation) = &mut state.conversation
            && &conversation.key == key
        {
            conversation.settings.extend(fields);
        }
        Self::publish_event(&mut state, event);
    }

    fn ui_request(&self, question: Arc<RpcUiQuestion>) {
        let mut wire = question.request_wire();
        wire.insert("key".into(), json!(question.key));
        if let Some(requested_at) = question.requested_at {
            wire.insert("requestedAt".into(), json!(requested_at));
        }
        let event = self.encode_event(wire);
        let mut state = self.state.lock();
        if let Some(conversation) = &mut state.conversation
            && conversation.key == question.key
        {
            conversation
                .open_ui_requests
                .insert(question.request_id.clone(), question);
        }
        Self::publish_event(&mut state, event);
    }

    fn ui_resolved(&self, question: &RpcUiQuestion, reason: RpcUiResolution) {
        let wire = Map::from_iter([
            ("type".into(), json!("extension_ui_resolved")),
            ("key".into(), json!(question.key)),
            ("requestId".into(), json!(question.request_id)),
            ("reason".into(), json!(reason)),
        ]);
        let event = self.encode_event(wire);
        let mut state = self.state.lock();
        if let Some(conversation) = &mut state.conversation
            && conversation.key == question.key
        {
            conversation.open_ui_requests.remove(&question.request_id);
        }
        Self::publish_event(&mut state, event);
    }

    fn event(&self, wire: Map<String, Value>) {
        let event = self.encode_event(wire);
        Self::publish_event(&mut self.state.lock(), event);
    }

    fn diagnostic(&self, text: &str) {
        self.on_stderr(text.trim_end_matches('\n'));
    }

    fn runtime_diagnostic(&self, diagnostic: &AgentSessionRuntimeDiagnostic) {
        let prefix = match diagnostic.kind {
            RuntimeDiagnosticKind::Info => "",
            RuntimeDiagnosticKind::Warning => "Warning: ",
            RuntimeDiagnosticKind::Error | RuntimeDiagnosticKind::ExtensionLoadFailure => "Error: ",
        };
        self.diagnostic(&format!("{prefix}{}", diagnostic.message));
    }

    fn response(&self, host_id: &str, response: Value) {
        let Value::Object(mut wire) = response else {
            return;
        };
        let Some(pending) = self.state.lock().pending.remove(host_id) else {
            return;
        };
        pending.restore_id(&mut wire);
        wire.insert("session".into(), json!(self.id));
        pending.client.send(&Value::Object(wire));
    }

    fn session_event(
        &self,
        key: &ConversationKey,
        event: SessionEventSnapshot<'_>,
        wire: Value,
        capture_messages: &dyn Fn() -> Option<Vec<AgentMessage>>,
    ) {
        let Value::Object(mut wire) = wire else {
            return;
        };
        wire.insert("key".into(), json!(key));
        let _publication = self.history_publication.lock();
        let replacement = match &event {
            SessionEventSnapshot::Event(AgentSessionEvent::AgentSettled { .. }) => {
                self.trace("agent_settled");
                self.state
                    .lock()
                    .history(key)
                    .and_then(PublishedHistory::replacement)
            }
            SessionEventSnapshot::Event(AgentSessionEvent::CompactionEnd {
                result: Some(_),
                ..
            }) => capture_messages(),
            SessionEventSnapshot::Event(AgentSessionEvent::BashExecutionUpdate {
                id: Some(id),
                ..
            }) => {
                if let Some(pending) = self.state.lock().pending.get(id) {
                    pending.restore_id(&mut wire);
                }
                None
            }
            _ => None,
        };
        if let Some(messages) = &replacement {
            wire.insert("messages".into(), json!(messages));
        }
        let encoded = self.encode_event(wire);
        let mut state = self.state.lock();
        if let Some(conversation) = state
            .conversation
            .as_mut()
            .filter(|conversation| &conversation.key == key)
        {
            if let (Some(history), Some(messages)) = (&conversation.history, replacement) {
                history.replace(messages);
            }
            conversation.apply_session_event(event);
        }
        Self::publish_event(&mut state, encoded);
    }

    fn bash_history(&self, key: &ConversationKey, session: &AgentSession) {
        let _publication = self.history_publication.lock();
        let replacement = match self.state.lock().history(key) {
            Some(history) => history.replacement(),
            None => Some(session.messages()),
        };
        let Some(messages) = replacement else {
            return;
        };
        let mut wire = Map::new();
        wire.insert("type".into(), json!("session_state_changed"));
        wire.insert("key".into(), json!(key));
        wire.insert("messages".into(), json!(&messages));
        let event = self.encode_event(wire);
        let mut state = self.state.lock();
        if let Some(history) = state.history(key) {
            history.replace(messages);
        }
        Self::publish_event(&mut state, event);
    }

    fn before_snapshot_response(&self) -> Option<BoxFuture<'static, ()>> {
        self.before_snapshot_response.as_ref().map(|hook| hook())
    }

    fn before_acceptance(&self, request: &RpcRequest) -> Option<BoxFuture<'static, ()>> {
        self.before_acceptance
            .as_ref()
            .and_then(|hook| hook(&request.to_wire_fields()))
    }
}

/// The process a hosted session sees: it never signals or exits the real process. `exit` only
/// reports that this session is over.
pub(crate) struct SessionProcess {
    pub(crate) on_exit: Box<dyn Fn(i32) + Send + Sync>,
    pub(crate) children: Arc<DetachedChildTracker>,
    pub(crate) environment: SessionEnvironment,
}

impl PrintModeProcess for SessionProcess {
    fn on_signal(
        &self,
        _signal: ShutdownSignal,
        _handler: Arc<dyn Fn() + Send + Sync>,
    ) -> Box<dyn FnOnce() + Send> {
        Box::new(|| {})
    }

    fn exit(&self, code: i32) {
        (self.on_exit)(code);
    }

    fn kill_tracked_detached_children(&self) {
        self.children.kill_all(
            HostPlatform::current(),
            &self.environment,
            &SystemProcessControl,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pixy_core::modes::{json_event::capture_session_event, rpc::rpc_types::RpcUiQuestionKind};

    #[test]
    fn session_event_encodes_outside_the_lock_and_shares_its_body_with_broadcast() {
        let (key, mut session) = session_for_rpc_output();
        Arc::get_mut(&mut session).unwrap().encoded_line_address = Some(0.into());
        let (out, mut output) = mpsc::unbounded_channel();
        let client = Client {
            id: 1,
            out,
            event_slots: Arc::new(Semaphore::new(1)),
            response_slots: Arc::new(Semaphore::new(1)),
            ui_response_slots: Arc::new(Semaphore::new(1)),
            response_slot: None,
            kick: CancellationToken::new(),
        };
        let (ready, _wake) = watch::channel(());
        session.state.lock().attached.insert(
            client.id,
            Attachment {
                next_seq: 1,
                ready,
                lifetime: client.kick.child_token().drop_guard(),
                client,
            },
        );
        let payload = "result".repeat(16_384);
        let event = AgentSessionEvent::EntryAppended {
            entry: Arc::new(json!({"type": "custom", "data": payload})),
        };
        let (event, wire) = capture_session_event(&event).unwrap();
        session.session_event(&key, event, wire, &|| None);

        let (seq, body) = session.state.lock().buffer[0].clone();
        let Output::Event { line, .. } = output.try_recv().unwrap() else {
            panic!("expected a broadcast event");
        };
        let WireLine::Event {
            body: broadcast, ..
        } = &line
        else {
            panic!("expected an event body");
        };
        assert!(Arc::ptr_eq(&body, broadcast));
        assert_eq!(
            body.line.as_ptr().addr(),
            session
                .encoded_line_address
                .as_ref()
                .unwrap()
                .load(Ordering::Relaxed)
        );
        let wire: Value = serde_json::from_str(&line.parts().concat()).unwrap();
        assert_eq!(wire["seq"], seq);
        assert_eq!(wire["key"], json!(key));
        assert_eq!(wire["entry"]["data"], payload);
    }

    fn session_for_rpc_output() -> (ConversationKey, Arc<Session>) {
        let key = ConversationKey {
            conversation_id: "conversation".into(),
            generation: 1,
        };
        let conversation = Conversation {
            key: key.clone(),
            cwd: PathBuf::new(),
            session_file: Value::Null,
            settings: Map::from_iter([
                ("isStreaming".into(), json!(false)),
                ("thinkingLevel".into(), json!("off")),
            ]),
            is_streaming: false,
            history: None,
            assistant: None,
            tools: Vec::new(),
            queue: Some(HostedQueue::default()),
            open_ui_requests: HashMap::new(),
        };
        let (input, _commands) = mpsc::unbounded_channel();
        let session = Session::new(
            "test".into(),
            Some(conversation),
            4,
            input,
            None,
            None,
            None,
        );
        (key, session)
    }

    #[test]
    fn rpc_output_cannot_patch_snapshot_state() {
        let (key, session) = session_for_rpc_output();
        session.event(
            json!({
                "type": "session_state_changed", "key": key, "state": {"thinkingLevel": "high"},
            })
            .as_object()
            .unwrap()
            .clone(),
        );
        let snapshot = session.snapshot();
        assert_eq!(snapshot.snapshot_seq, 1);
        assert_eq!(snapshot.state["thinkingLevel"], "off");
    }

    #[test]
    fn rpc_output_cannot_open_a_question() {
        let (key, session) = session_for_rpc_output();
        session.event(
            json!({
                "type": "extension_ui_request", "id": "question", "method": "confirm", "key": key,
            })
            .as_object()
            .unwrap()
            .clone(),
        );
        let listed = session.summary();
        assert_eq!(listed["lastSeq"], 1);
        assert_eq!(listed["pendingUiRequestCount"], 0);
    }

    #[test]
    fn rpc_output_cannot_claim_a_pending_response() {
        let (key, session) = session_for_rpc_output();
        let (out, mut responses) = mpsc::unbounded_channel();
        session.state.lock().pending.insert(
            "h1".into(),
            Pending {
                id: Some(json!("original")),
                command: RpcCommand::GetState,
                client: Client {
                    id: 1,
                    out,
                    event_slots: Arc::new(Semaphore::new(1)),
                    response_slots: Arc::new(Semaphore::new(1)),
                    ui_response_slots: Arc::new(Semaphore::new(1)),
                    response_slot: None,
                    kick: CancellationToken::new(),
                },
            },
        );
        session.event(
            json!({
                "type": "response", "command": "get_state", "id": "h1", "success": true, "key": key,
            })
            .as_object()
            .unwrap()
            .clone(),
        );
        assert!(responses.try_recv().is_err());
        assert!(session.state.lock().pending.contains_key("h1"));
        session.response(
            "h1",
            json!({"id": "h1", "type": "response", "command": "get_state", "success": true, "key": key}),
        );
        let Output::Control(line, _) = responses.try_recv().unwrap() else {
            panic!("expected a control response");
        };
        assert_eq!(
            &*line,
            protocol::encode(&json!({
                "id": "original", "type": "response", "command": "get_state", "success": true,
                "key": key, "session": "test",
            }))
        );
    }

    #[test]
    fn rpc_output_cannot_change_the_snapshot_queue() {
        let key = ConversationKey {
            conversation_id: "conversation".into(),
            generation: 1,
        };
        let initial_queue = Some(HostedQueue::default());
        let conversation = Conversation {
            key: key.clone(),
            cwd: PathBuf::new(),
            session_file: Value::Null,
            settings: Map::from_iter([("isStreaming".into(), json!(false))]),
            is_streaming: false,
            history: None,
            assistant: None,
            tools: Vec::new(),
            queue: initial_queue.clone(),
            open_ui_requests: HashMap::new(),
        };
        let (input, _commands) = mpsc::unbounded_channel();
        let session = Session::new(
            "test".into(),
            Some(conversation),
            4,
            input,
            None,
            None,
            None,
        );
        session.event(
            json!({
                "type": "queue_update", "steering": ["stdout"], "followUp": [], "key": key,
            })
            .as_object()
            .unwrap()
            .clone(),
        );
        let snapshot = session.snapshot();
        assert_eq!(snapshot.snapshot_seq, 1);
        assert_eq!(snapshot.queue, initial_queue);

        let current_event = AgentSessionEvent::QueueUpdate {
            steering: vec!["current".into()],
            follow_up: Vec::new(),
        };
        let (event, wire) = capture_session_event(&current_event).unwrap();
        session.session_event(&key, event, wire, &|| None);
        let stale_key = ConversationKey {
            generation: 0,
            ..key
        };
        let stale_event = AgentSessionEvent::QueueUpdate {
            steering: vec!["stale".into()],
            follow_up: Vec::new(),
        };
        let (event, wire) = capture_session_event(&stale_event).unwrap();
        session.session_event(&stale_key, event, wire, &|| None);
        let snapshot = session.snapshot();
        assert_eq!(snapshot.snapshot_seq, 3);
        assert_eq!(
            json!(snapshot.queue),
            json!({"steering": ["current"], "followUp": []})
        );
        let state = session.state.lock();
        let stale_line = &state.buffer.back().unwrap().1.line;
        let stale_key_wire = state.key_runs.back().unwrap().key.as_deref().unwrap();
        assert_eq!(
            stale_line.replace('\0', stale_key_wire),
            protocol::encode(&json!({
                "type": "queue_update", "steering": ["stale"], "followUp": [], "key": stale_key,
                "session": "test", "seq": 3,
            }))
        );
    }

    #[test]
    fn open_question_answers_use_general_response_slots_before_the_reserve() {
        let (out, _unwritten_responses) = mpsc::unbounded_channel();
        let client = Client {
            id: 1,
            out,
            event_slots: Arc::new(Semaphore::new(1)),
            response_slots: Arc::new(Semaphore::new(5)),
            ui_response_slots: Arc::new(Semaphore::new(4)),
            response_slot: None,
            kick: CancellationToken::new(),
        };
        for answer in 1..=5 {
            client
                .reserve_response(true)
                .unwrap_or_else(|| panic!("answer {answer} was refused"))
                .send(&json!({"id": answer, "success": true}));
        }
        assert_eq!(client.response_slots.available_permits(), 0);
        assert_eq!(client.ui_response_slots.available_permits(), 4);
        assert!(client.reserve_response(false).is_none());
        assert!(client.reserve_response(true).is_some());
    }

    #[tokio::test]
    async fn create_and_attach_capture_the_same_activity_as_list() {
        let key = ConversationKey {
            conversation_id: "conversation".into(),
            generation: 1,
        };
        let conversation = Conversation {
            key: key.clone(),
            cwd: PathBuf::new(),
            session_file: Value::Null,
            settings: Map::from_iter([
                ("isStreaming".into(), json!(false)),
                ("sessionName".into(), Value::Null),
            ]),
            is_streaming: false,
            history: None,
            assistant: None,
            tools: Vec::new(),
            queue: None,
            open_ui_requests: HashMap::new(),
        };
        let (input, _commands) = mpsc::unbounded_channel();
        let session = Session::new(
            "test".into(),
            Some(conversation),
            4,
            input,
            None,
            None,
            None,
        );
        for (seq, streaming, pending) in [(1, true, 0), (2, true, 1)] {
            if seq == 1 {
                let event = AgentSessionEvent::AgentStart;
                let (event, wire) = capture_session_event(&event).unwrap();
                session.session_event(&key, event, wire, &|| None);
            } else {
                session.ui_request(Arc::new(RpcUiQuestion {
                    key: key.clone(),
                    request_id: "question".into(),
                    kind: RpcUiQuestionKind::Input,
                    payload: Map::new(),
                    requested_at: None,
                    expires_at: None,
                }));
            }
            let listed = session.summary();
            for command in [protocol::CREATE, protocol::ATTACH] {
                let (out, mut output) = mpsc::unbounded_channel();
                let client = Client {
                    id: 1,
                    out,
                    event_slots: Arc::new(Semaphore::new(1)),
                    response_slots: Arc::new(Semaphore::new(1)),
                    ui_response_slots: Arc::new(Semaphore::new(1)),
                    response_slot: None,
                    kick: CancellationToken::new(),
                };
                session.attach(&client, None, command, 0, None);
                let Output::Control(line, _) = output.try_recv().unwrap() else {
                    panic!("expected the response before replay");
                };
                let response: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(response["command"], command);
                let data = &response["data"];
                assert_eq!(data["lastSeq"], seq);
                assert_eq!(data["isStreaming"], streaming);
                assert_eq!(data["pendingUiRequestCount"], pending);
                for field in ["lastSeq", "isStreaming", "pendingUiRequestCount"] {
                    assert_eq!(data[field], listed[field]);
                }
            }
        }
    }

    #[test]
    fn full_timing_queue_drops_lines_without_stalling_session_io() {
        let (out, lines) = thread_channel::sync_channel(1);
        let timing = Arc::new(TimingWriter {
            out,
            dropped: Arc::default(),
        });
        let (input, mut commands) = mpsc::unbounded_channel();
        let mut session = Session::new("test".to_owned(), None, 4, input, None, None, None);
        Arc::get_mut(&mut session).unwrap().timing = Some((
            timing.clone(),
            Arc::new(|| std::time::UNIX_EPOCH + std::time::Duration::from_micros(1_234_567)),
        ));
        let client = Client {
            id: 1,
            out: mpsc::unbounded_channel().0,
            event_slots: Arc::new(Semaphore::new(1)),
            response_slots: Arc::new(Semaphore::new(1)),
            ui_response_slots: Arc::new(Semaphore::new(1)),
            response_slot: None,
            kick: CancellationToken::new(),
        };
        let prompt = json!({"type": "prompt", "message": "hello"})
            .as_object()
            .unwrap()
            .clone();

        session
            .forward(&client, RpcRequest::decode(prompt).unwrap())
            .unwrap();
        let key = ConversationKey {
            conversation_id: "conversation".into(),
            generation: 1,
        };
        let event = AgentSessionEvent::AgentSettled { aborted: false };
        let (event, wire) = capture_session_event(&event).unwrap();
        session.session_event(&key, event, wire, &|| None);
        assert_eq!(
            commands.try_recv().unwrap().to_wire_fields()["message"],
            "hello"
        );
        let state = session.state.lock();
        assert_eq!(state.buffer.len(), 1);
        let key_wire = state.key_runs[0].key.as_deref().unwrap();
        let line = state.buffer[0].1.line.replace('\0', key_wire);
        assert_eq!(
            serde_json::from_str::<Value>(&line).unwrap()["type"],
            "agent_settled"
        );
        assert_eq!(
            lines.try_recv().unwrap(),
            "pixy serve: timing session=test event=prompt_received t_us=1234567"
        );
        assert!(lines.try_recv().is_err());
        assert_eq!(timing.dropped.load(Ordering::Relaxed), 1);
    }
}
