//! One hosted session: its RPC loop, its buffered events and the clients attached to it.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::{self, Write},
    ops::Range,
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc as thread_channel,
    },
};

use futures::future::BoxFuture;
use parking_lot::Mutex;
use pixy_core::{
    core::{
        agent_session::AgentSession,
        agent_session_runtime::{ConversationChanged, ConversationKey},
        output_guard::OutputSink,
        session_environment::SessionEnvironment,
    },
    modes::{
        print_mode::{PrintModeProcess, ShutdownSignal},
        rpc::rpc_mode::{
            HostedHistoryEvent, HostedRpc, HostedSnapshot, PublishedHistory, RpcCommand,
            RpcRequest, conversation_failure, rpc_session_state,
        },
    },
    utils::{
        platform::HostPlatform,
        shell::{DetachedChildTracker, SystemProcessControl},
    },
};
use serde_json::{Map, Value, json, value::RawValue};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::protocol;

pub(crate) enum Output {
    Control(Arc<str>, Option<Arc<OwnedSemaphorePermit>>),
    Confirmed(Arc<str>, oneshot::Sender<()>),
    Event {
        line: Arc<str>,
        gap: Option<String>,
        slot: OwnedSemaphorePermit,
        subscription: CancellationToken,
    },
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
}

struct Attachment {
    client: Client,
    next_seq: u64,
    ready: watch::Sender<()>,
    lifetime: DropGuard,
}

struct KeyRun {
    last_seq: u64,
    key: Option<Box<str>>,
}

struct State {
    conversation: Option<Conversation>,
    next_seq: u64,
    capacity: usize,
    buffer: VecDeque<(u64, Arc<str>)>,
    key_runs: VecDeque<KeyRun>,
    attached: HashMap<u64, Attachment>,
    pending: HashMap<String, Pending>,
    exit_code: Option<i32>,
}

pub type BeforeAcceptance =
    Arc<dyn Fn(&Map<String, Value>) -> Option<BoxFuture<'static, ()>> + Send + Sync>;

pub type BeforeSnapshotResponse = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

pub(crate) struct Conversation {
    key: ConversationKey,
    cwd: PathBuf,
    session_file: Value,
    settings: Value,
    history: Option<PublishedHistory>,
    assistant: Value,
    tools: Vec<Value>,
    queue: Value,
    open_ui_requests: HashSet<String>,
}

impl Conversation {
    pub(crate) fn new(key: ConversationKey, session: &AgentSession) -> Result<Self, String> {
        let settings = rpc_session_state(session)?;
        Ok(Self {
            key,
            cwd: session.session_manager().lock().get_cwd().to_owned(),
            session_file: settings["sessionFile"].clone(),
            settings,
            history: None,
            assistant: Value::Null,
            tools: Vec::new(),
            queue: json!({"steering": session.get_steering_messages(), "followUp": session.get_follow_up_messages()}),
            open_ui_requests: HashSet::new(),
        })
    }

    fn apply(&mut self, wire: &Map<String, Value>) {
        let event = |field: &str| wire.get(field).unwrap_or(&Value::Null);
        match event("type").as_str().unwrap_or_default() {
            "agent_start" => self.settings["isStreaming"] = json!(true),
            "agent_settled" => {
                self.settings["isStreaming"] = json!(false);
                self.assistant = Value::Null;
                self.tools.clear();
            }
            "message_start" if event("message")["role"] == "assistant" => {
                self.assistant = event("message").clone();
            }
            "message_update" => {
                self.update_assistant(event("assistantMessageEvent"), event("usage"));
            }
            "message_end" if event("message")["role"] == "assistant" => {
                self.assistant = Value::Null;
            }
            "tool_execution_start" | "tool_execution_update" => {
                let mut tool = Map::new();
                for field in [
                    "toolCallId",
                    "toolName",
                    "args",
                    "parentToolCallId",
                    "partialResult",
                ] {
                    if let Some(value) = wire.get(field) {
                        tool.insert(field.to_owned(), value.clone());
                    }
                }
                if let Some(previous) = self
                    .tools
                    .iter_mut()
                    .find(|tool| tool["toolCallId"] == *event("toolCallId"))
                {
                    *previous = Value::Object(tool);
                } else {
                    self.tools.push(Value::Object(tool));
                }
            }
            "tool_execution_end" => self
                .tools
                .retain(|tool| tool["toolCallId"] != *event("toolCallId")),
            "queue_update" => {
                self.queue = json!({"steering": event("steering"), "followUp": event("followUp")});
            }
            "extension_ui_request"
                if matches!(
                    event("method").as_str(),
                    Some("select" | "confirm" | "input" | "editor")
                ) && let Some(id) = event("id").as_str() =>
            {
                self.open_ui_requests.insert(id.to_owned());
            }
            "extension_ui_resolved" => {
                if let Some(id) = event("requestId").as_str() {
                    self.open_ui_requests.remove(id);
                }
            }
            "compaction_start" => self.settings["isCompacting"] = json!(true),
            "compaction_end" => {
                self.settings["isCompacting"] = json!(false);
            }
            "session_info_changed" => self.settings["sessionName"] = event("name").clone(),
            "thinking_level_changed" => self.settings["thinkingLevel"] = event("level").clone(),
            "session_state_changed" => {
                if let Some(state) = event("state").as_object() {
                    self.settings
                        .as_object_mut()
                        .expect("RPC state object")
                        .extend(state.clone());
                }
            }
            _ => {}
        }
    }

    fn update_assistant(&mut self, event: &Value, usage: &Value) {
        if self.assistant.is_null() {
            return;
        }
        self.assistant["usage"] = usage.clone();
        match event["type"].as_str() {
            Some("done") => self.assistant = event["message"].clone(),
            Some("error") => self.assistant = event["error"].clone(),
            _ => {}
        }
        let Some(index) = event["contentIndex"]
            .as_u64()
            .and_then(|index| usize::try_from(index).ok())
        else {
            return;
        };
        let Some(blocks) = self.assistant["content"].as_array_mut() else {
            return;
        };
        if blocks.len() <= index {
            blocks.resize(index + 1, Value::Null);
        }
        let block = &mut blocks[index];
        let field = match event["type"].as_str() {
            Some("text_start") => {
                *block = json!({"type": "text", "text": ""});
                return;
            }
            Some("thinking_start") => {
                *block = json!({"type": "thinking", "thinking": ""});
                return;
            }
            Some("toolcall_start") => {
                *block = json!({"type": "toolCall", "id": event["id"], "name": event["toolName"], "arguments": {}, "partialJson": ""});
                return;
            }
            Some("toolcall_end") => {
                *block = event["toolCall"].clone();
                if block.is_object() {
                    block["type"] = json!("toolCall");
                }
                return;
            }
            Some("text_delta" | "text_end") => "text",
            Some("thinking_delta" | "thinking_end") => "thinking",
            Some("toolcall_delta") => "partialJson",
            _ => return,
        };
        if let Some(content) = event.get("content") {
            block[field] = content.clone();
        } else if let Some(delta) = event["delta"].as_str() {
            let mut buffer = match block[field].take() {
                Value::String(text) => text,
                _ => String::new(),
            };
            buffer.push_str(delta);
            block[field] = Value::String(buffer);
        }
    }

    fn snapshot(&self, seq: u64, pending_ui_requests: Vec<Value>) -> HostedSnapshot {
        HostedSnapshot {
            key: self.key.clone(),
            snapshot_seq: seq,
            messages: self
                .history
                .as_ref()
                .map_or_else(Vec::new, PublishedHistory::capture),
            state: self.settings.clone(),
            assistant: self.assistant.clone(),
            tools: self.tools.clone(),
            queue: self.queue.clone(),
            pending_ui_requests,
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

pub struct Session {
    id: String,
    before_acceptance: Option<BeforeAcceptance>,
    before_snapshot_response: Option<BeforeSnapshotResponse>,
    input: Mutex<Option<mpsc::UnboundedSender<RpcRequest>>>,
    state: Mutex<State>,
    closed: watch::Sender<Option<i32>>,
    requests: AtomicU64,
    timing: Option<Arc<TimingWriter>>,
}

impl Session {
    pub(crate) fn new(
        id: String,
        conversation: Option<Conversation>,
        capacity: usize,
        input: mpsc::UnboundedSender<RpcRequest>,
        trace_timing: bool,
        before_acceptance: Option<BeforeAcceptance>,
        before_snapshot_response: Option<BeforeSnapshotResponse>,
    ) -> Arc<Self> {
        Arc::new(Self {
            id,
            before_acceptance,
            before_snapshot_response,
            input: Mutex::new(Some(input)),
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
            timing: if trace_timing { timing_writer() } else { None },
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
            "title": conversation.settings["sessionName"],
            "state": if closed { "closed" } else { "running" },
            "lastSeq": state.next_seq - 1,
            "isStreaming": !closed && conversation.settings["isStreaming"] == true,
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
                .is_some_and(|conversation| conversation.open_ui_requests.contains(request_id))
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
        let Some((_, line)) = buffer.get((seq - first) as usize) else {
            return false;
        };
        let run = &key_runs[key_runs.partition_point(|run| run.last_seq < seq)];
        let line = match &run.key {
            Some(key) => {
                let (before, after) = line.split_once('\0').expect("buffered key position");
                Arc::from(format!("{before}{key}{after}"))
            }
            None => line.clone(),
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
        let original = command.id.replace(json!(request));
        let input = self.input.lock();
        let Some(input) = input.as_ref() else {
            return Err("The session is closing".to_owned());
        };
        self.state.lock().pending.insert(
            request.clone(),
            Pending {
                client: client.clone(),
                id: original,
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
        let Some(timing) = &self.timing else {
            return;
        };
        let micros = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_micros());
        timing.submit(format!(
            "pixy serve: timing session={} event={event} t_us={micros}",
            self.id
        ));
    }

    pub(crate) fn on_output_line(&self, line: &str) {
        if self.timing.is_some() && line.starts_with("{\"type\":\"agent_settled\"") {
            self.trace("agent_settled");
        }
        if line.ends_with('}')
            && let Ok(shape) = serde_json::from_str::<EventShape<'_>>(line)
            && shape.plain
        {
            self.emit_line(line, shape.key_range(line));
            return;
        }
        self.on_output_line_decoded(line);
    }

    fn on_output_line_decoded(&self, line: &str) {
        let Ok(Value::Object(wire)) = serde_json::from_str::<Value>(line) else {
            self.emit(json!({"type": protocol::STDERR, "text": line}));
            return;
        };
        if wire.get("type").and_then(Value::as_str) == Some("response") {
            self.route_response(wire);
            return;
        }
        self.emit(Value::Object(wire));
    }

    pub(crate) fn on_stderr(&self, text: &str) {
        self.emit(json!({"type": protocol::STDERR, "text": text}));
    }

    pub(crate) fn on_exit(&self, code: i32) {
        let mut state = self.state.lock();
        if state.exit_code.is_some() {
            return;
        }
        state.exit_code = Some(code);
        state.pending.clear();
        if let Some(conversation) = &mut state.conversation {
            conversation.history = None;
            conversation.assistant = Value::Null;
            conversation.tools = Vec::new();
            conversation.queue = Value::Null;
            conversation.open_ui_requests.clear();
        }
        let mut event = Map::new();
        event.insert("type".into(), json!(protocol::SESSION_CLOSED));
        event.insert("exitCode".into(), json!(code));
        self.publish_event(&mut state, event);
        self.closed.send_replace(Some(code));
    }

    fn route_response(&self, mut wire: Map<String, Value>) {
        let Some(request) = wire.get("id").and_then(Value::as_str) else {
            return;
        };
        let Some(pending) = self.state.lock().pending.remove(request) else {
            return;
        };
        match pending.id {
            Some(id) => {
                wire.insert("id".into(), id);
            }
            None => {
                wire.remove("id");
            }
        }
        wire.insert("session".into(), json!(self.id));
        pending.client.send(&Value::Object(wire));
    }

    fn emit(&self, event: Value) {
        let Value::Object(mut wire) = event else {
            return;
        };
        let mut state = self.state.lock();
        if let Some(conversation) = &mut state.conversation
            && wire.get("key").is_some_and(|key| {
                key["generation"] == conversation.key.generation
                    && key["conversationId"] == conversation.key.conversation_id
            })
        {
            conversation.apply(&wire);
        }
        if wire.get("type").and_then(Value::as_str) == Some("bash_execution_update")
            && let Some(request) = wire.get("id").and_then(Value::as_str)
            && let Some(pending) = state.pending.get(request)
        {
            match &pending.id {
                Some(original) => {
                    let original = original.clone();
                    wire.insert("id".into(), original);
                }
                None => {
                    wire.remove("id");
                }
            }
        }
        self.publish_event(&mut state, wire);
    }

    fn publish_event(&self, state: &mut State, mut wire: Map<String, Value>) {
        let seq = state.next_seq;
        state.next_seq += 1;
        wire.insert("session".into(), json!(self.id));
        wire.insert("seq".into(), json!(seq));
        let keyed = wire.contains_key("key");
        let line = protocol::encode(&Value::Object(wire));
        let key_range = if keyed {
            serde_json::from_str::<EventShape<'_>>(&line)
                .ok()
                .and_then(|shape| shape.key_range(&line))
        } else {
            None
        };
        Self::publish(state, seq, line, key_range);
    }

    fn emit_line(&self, line: &str, key_range: Option<Range<usize>>) {
        let mut state = self.state.lock();
        let seq = state.next_seq;
        state.next_seq += 1;
        let session = serde_json::to_string(&self.id).unwrap_or_default();
        let body = line.strip_suffix('}').unwrap_or(line);
        let separator = if body.ends_with('{') { "" } else { "," };
        let line = format!("{body}{separator}\"session\":{session},\"seq\":{seq}}}");
        Self::publish(&mut state, seq, line, key_range);
    }

    fn publish(state: &mut State, seq: u64, line: String, key_range: Option<Range<usize>>) {
        if state.buffer.len() >= state.capacity
            && let Some((evicted, _)) = state.buffer.pop_front()
            && state
                .key_runs
                .front()
                .is_some_and(|run| run.last_seq == evicted)
        {
            state.key_runs.pop_front();
        }
        let (key, buffered): (_, Arc<str>) = match key_range {
            Some(range) => (
                Some(&line[range.clone()]),
                Arc::from(format!("{}\0{}", &line[..range.start], &line[range.end..])),
            ),
            None => (None, Arc::from(line.as_str())),
        };
        if let Some(run) = state.key_runs.back_mut()
            && run.key.as_deref() == key
        {
            run.last_seq = seq;
        } else {
            state.key_runs.push_back(KeyRun {
                last_seq: seq,
                key: key.map(Box::from),
            });
        }
        let mut live = key.is_none().then(|| buffered.clone());
        state.buffer.push_back((seq, buffered));
        for attachment in state.attached.values_mut() {
            if attachment.client.is_gone() {
                continue;
            }
            if attachment.next_seq == seq
                && let Ok(slot) = attachment.client.event_slots.clone().try_acquire_owned()
            {
                let _ = attachment.client.out.send(Output::Event {
                    line: live.get_or_insert_with(|| Arc::from(line.as_str())).clone(),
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
        let mut state = self.state.lock();
        conversation.bind_history(session);
        state.conversation = Some(conversation);
        let Value::Object(wire) = json!({
            "type": protocol::CONVERSATION_CHANGED,
            "previous": change.previous,
            "current": change.current,
            "sessionFile": change.session_file,
            "reason": change.reason,
        }) else {
            unreachable!()
        };
        self.publish_event(&mut state, wire);
    }

    fn snapshot(&self, pending_ui_requests: Vec<Value>) -> HostedSnapshot {
        let state = self.state.lock();
        state
            .conversation
            .as_ref()
            .expect("host conversation initialized")
            .snapshot(state.next_seq - 1, pending_ui_requests)
    }

    fn history_event(&self, key: &ConversationKey, event: Value, change: HostedHistoryEvent) {
        let Value::Object(mut wire) = event else {
            return;
        };
        if matches!(change, HostedHistoryEvent::Settled) {
            self.trace("agent_settled");
        }
        let mut state = self.state.lock();
        let current = state
            .conversation
            .as_mut()
            .filter(|conversation| &conversation.key == key);
        let history = current
            .as_ref()
            .and_then(|conversation| conversation.history.as_ref());
        let replacement = match change {
            HostedHistoryEvent::Append(message) => {
                if let Some(history) = history {
                    history.append(message);
                }
                None
            }
            HostedHistoryEvent::Replace(messages) => Some(messages),
            HostedHistoryEvent::Settled => history.and_then(PublishedHistory::replacement),
            HostedHistoryEvent::Bash(source) => {
                let replacement = match history {
                    Some(history) => history.replacement(),
                    None => Some(source.messages()),
                };
                if replacement.is_none() {
                    return;
                }
                replacement
            }
        };
        if let Some(messages) = replacement {
            wire.insert("messages".into(), json!(&messages));
            if let Some(history) = history {
                history.replace(messages);
            }
        }
        if let Some(conversation) = current {
            conversation.apply(&wire);
        }
        self.publish_event(&mut state, wire);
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

struct EventShape<'a> {
    plain: bool,
    key: Option<&'a RawValue>,
}

impl EventShape<'_> {
    fn key_range(&self, line: &str) -> Option<Range<usize>> {
        let key = self.key?.get();
        let start = key.as_ptr().addr() - line.as_ptr().addr();
        Some(start..start + key.len())
    }
}

impl<'de> serde::Deserialize<'de> for EventShape<'de> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visit;
        impl<'de> serde::de::Visitor<'de> for Visit {
            type Value = EventShape<'de>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut plain_type = false;
                let mut reserved = false;
                let mut conversation_key = None;
                while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
                    match key.as_ref() {
                        "type" => {
                            let kind = map.next_value::<Value>()?;
                            plain_type = kind.as_str().is_some_and(|kind| {
                                !matches!(
                                    kind,
                                    "response"
                                        | "bash_execution_update"
                                        | "agent_start"
                                        | "agent_settled"
                                        | "message_start"
                                        | "message_update"
                                        | "message_end"
                                        | "tool_execution_start"
                                        | "tool_execution_update"
                                        | "tool_execution_end"
                                        | "queue_update"
                                        | "extension_ui_request"
                                        | "extension_ui_resolved"
                                        | "compaction_start"
                                        | "compaction_end"
                                        | "session_info_changed"
                                        | "thinking_level_changed"
                                        | "session_state_changed"
                                )
                            });
                        }
                        "session" | "seq" => {
                            reserved = true;
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                        "key" => conversation_key = Some(map.next_value()?),
                        _ => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(EventShape {
                    plain: plain_type && !reserved,
                    key: conversation_key,
                })
            }
        }
        deserializer.deserialize_map(Visit)
    }
}

type LineHandler = Box<dyn Fn(&str) + Send + Sync>;

/// Collects the RPC loop's raw stdout into lines for the session's event stream.
pub(crate) struct LineSink {
    pending: Mutex<Vec<u8>>,
    on_line: LineHandler,
    on_stderr: LineHandler,
}

impl LineSink {
    pub(crate) fn new(on_line: LineHandler, on_stderr: LineHandler) -> Self {
        Self {
            pending: Mutex::new(Vec::new()),
            on_line,
            on_stderr,
        }
    }

    fn push(&self, bytes: &[u8]) {
        let lines: Vec<Vec<u8>> = {
            let mut pending = self.pending.lock();
            pending.extend_from_slice(bytes);
            let mut lines = Vec::new();
            while let Some(end) = pending.iter().position(|byte| *byte == b'\n') {
                let mut line: Vec<u8> = pending.drain(..=end).collect();
                line.pop();
                lines.push(line);
            }
            lines
        };
        for line in lines {
            (self.on_line)(&String::from_utf8_lossy(&line));
        }
    }
}

impl OutputSink for LineSink {
    fn write_stdout(&self, text: &str) -> io::Result<()> {
        self.push(text.as_bytes());
        Ok(())
    }

    fn write_stderr(&self, text: &str) -> io::Result<()> {
        (self.on_stderr)(text.trim_end_matches('\n'));
        Ok(())
    }

    fn flush_stdout(&self) -> io::Result<()> {
        Ok(())
    }

    fn try_write_stdout(&self, bytes: &[u8]) -> io::Result<usize> {
        self.push(bytes);
        Ok(bytes.len())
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
            settings: json!({"isStreaming": false, "sessionName": null}),
            history: None,
            assistant: Value::Null,
            tools: Vec::new(),
            queue: Value::Null,
            open_ui_requests: HashSet::new(),
        };
        let (input, _commands) = mpsc::unbounded_channel();
        let session = Session::new(
            "test".into(),
            Some(conversation),
            4,
            input,
            false,
            None,
            None,
        );
        for (event, seq, streaming, pending) in [
            (json!({"type": "agent_start", "key": key}), 1, true, 0),
            (
                json!({"type": "extension_ui_request", "id": "question", "method": "input", "key": key}),
                2,
                true,
                1,
            ),
        ] {
            session.on_output_line(&protocol::encode(&event));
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
        let mut session = Session::new("test".to_owned(), None, 4, input, false, None, None);
        Arc::get_mut(&mut session).unwrap().timing = Some(timing.clone());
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
        session.on_output_line(r#"{"type":"agent_settled"}"#);
        assert_eq!(
            commands.try_recv().unwrap().to_wire_fields()["message"],
            "hello"
        );
        let state = session.state.lock();
        assert_eq!(state.buffer.len(), 1);
        assert_eq!(
            serde_json::from_str::<Value>(&state.buffer[0].1).unwrap()["type"],
            "agent_settled"
        );
        assert!(lines.try_recv().unwrap().contains("event=prompt_received"));
        assert!(lines.try_recv().is_err());
        assert_eq!(timing.dropped.load(Ordering::Relaxed), 1);
    }
}
