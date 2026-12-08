//! One hosted session: its RPC loop, its buffered events and the clients attached to it.

use std::{
    collections::{HashMap, VecDeque},
    io::{self, Write},
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc as thread_channel,
    },
    task::{Context, Poll},
};

use parking_lot::Mutex;
use pixy_core::{
    core::{output_guard::OutputSink, session_environment::SessionEnvironment},
    modes::print_mode::{PrintModeProcess, ShutdownSignal},
    utils::{
        platform::HostPlatform,
        shell::{DetachedChildTracker, SystemProcessControl},
    },
};
use serde_json::{Map, Value, json};
use tokio::{
    io::{AsyncRead, ReadBuf},
    sync::{mpsc, watch},
};
use tokio_util::sync::CancellationToken;

use crate::protocol;

/// A connected client as the sessions see it: a bounded queue of encoded lines. A client whose
/// queue overflows is disconnected and catches up with `since` when it reconnects.
#[derive(Clone)]
pub struct Client {
    pub id: u64,
    pub out: mpsc::Sender<Arc<str>>,
    pub kick: CancellationToken,
    pub gone: Arc<AtomicBool>,
}

impl Client {
    pub fn is_gone(&self) -> bool {
        self.gone.load(Ordering::SeqCst)
    }

    pub fn send_line(&self, line: Arc<str>) {
        if self.out.try_send(line).is_err() {
            self.kick.cancel();
        }
    }

    pub fn send(&self, value: &Value) {
        self.send_line(Arc::from(protocol::encode(value)));
    }
}

struct Pending {
    client: u64,
    id: Option<Value>,
}

struct Attachment {
    client: Client,
    generation: u64,
    backlog: Option<VecDeque<Arc<str>>>,
}

struct State {
    next_seq: u64,
    capacity: usize,
    buffer: VecDeque<(u64, Arc<str>)>,
    attached: HashMap<u64, Attachment>,
    generations: u64,
    pending: HashMap<String, Pending>,
    exit_code: Option<i32>,
}

pub type CwdSource = Box<dyn Fn() -> PathBuf + Send + Sync>;

enum Cwd {
    Live(CwdSource),
    Fixed(PathBuf),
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
    cwd: Mutex<Cwd>,
    input: Mutex<Option<mpsc::UnboundedSender<Vec<u8>>>>,
    state: Mutex<State>,
    closed: watch::Sender<Option<i32>>,
    requests: AtomicU64,
    timing: Option<Arc<TimingWriter>>,
}

impl Session {
    pub(crate) fn new(
        id: String,
        cwd: CwdSource,
        capacity: usize,
        input: mpsc::UnboundedSender<Vec<u8>>,
        trace_timing: bool,
    ) -> Arc<Self> {
        Arc::new(Self {
            id,
            cwd: Mutex::new(Cwd::Live(cwd)),
            input: Mutex::new(Some(input)),
            state: Mutex::new(State {
                next_seq: 1,
                capacity: capacity.max(1),
                buffer: VecDeque::new(),
                attached: HashMap::new(),
                generations: 0,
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
        match &*self.cwd.lock() {
            Cwd::Live(source) => source(),
            Cwd::Fixed(path) => path.clone(),
        }
    }

    pub fn exit_code(&self) -> Option<i32> {
        self.state.lock().exit_code
    }

    pub fn summary(&self) -> Value {
        let state = self.state.lock();
        json!({
            "session": self.id,
            "cwd": self.cwd().to_string_lossy(),
            "state": if state.exit_code.is_some() { "closed" } else { "running" },
            "exitCode": state.exit_code,
            "lastSeq": state.next_seq - 1,
            "attached": state.attached.len(),
        })
    }

    pub fn subscribe_closed(&self) -> watch::Receiver<Option<i32>> {
        self.closed.subscribe()
    }

    pub fn is_attached(&self, client: u64) -> bool {
        self.state.lock().attached.contains_key(&client)
    }

    /// Sends the response, then every buffered event after `since`, then keeps the client on the
    /// live stream. The replay runs up to the last event at attach time and is fed through the
    /// client's queue one line at a time; live events that arrive meanwhile wait behind it.
    pub fn attach(
        self: &Arc<Self>,
        client: &Client,
        id: Option<&Value>,
        command: &str,
        since: u64,
    ) {
        let mut state = self.state.lock();
        let last = state.next_seq - 1;
        let first = state.buffer.front().map_or(state.next_seq, |(seq, _)| *seq);
        let gap = since.saturating_add(1) < first;
        client.send(&protocol::success(
            id,
            command,
            Some(json!({
                "session": self.id,
                "cwd": self.cwd().to_string_lossy(),
                "state": if state.exit_code.is_some() { "closed" } else { "running" },
                "firstSeq": first,
                "lastSeq": last,
                "gap": gap,
            })),
        ));
        let replay: Vec<Arc<str>> = state
            .buffer
            .iter()
            .filter(|(seq, _)| *seq > since)
            .map(|(_, line)| line.clone())
            .collect();
        state.generations += 1;
        let generation = state.generations;
        let backlog = (!replay.is_empty()).then(VecDeque::new);
        state.attached.insert(
            client.id,
            Attachment {
                client: client.clone(),
                generation,
                backlog,
            },
        );
        drop(state);
        if replay.is_empty() {
            return;
        }
        let session = self.clone();
        let client = client.clone();
        tokio::spawn(async move {
            let mut replay = replay.into_iter();
            loop {
                let permit = tokio::select! {
                    () = client.kick.cancelled() => return,
                    permit = client.out.reserve() => match permit {
                        Ok(permit) => permit,
                        Err(_) => return,
                    },
                };
                let mut state = session.state.lock();
                let Some(attachment) = state.attached.get_mut(&client.id) else {
                    return;
                };
                if attachment.generation != generation {
                    return;
                }
                let next = replay
                    .next()
                    .or_else(|| attachment.backlog.as_mut().and_then(VecDeque::pop_front));
                match next {
                    Some(line) => permit.send(line),
                    None => {
                        attachment.backlog = None;
                        return;
                    }
                }
            }
        });
    }

    pub fn detach(&self, client: u64) -> bool {
        let mut state = self.state.lock();
        state.pending.retain(|_, pending| pending.client != client);
        state.attached.remove(&client).is_some()
    }

    /// Sends the command to the session's RPC loop. The command's `id` is replaced by a host id,
    /// so two clients may reuse the same id; the response gets the original back.
    pub fn forward(&self, client: &Client, mut command: Map<String, Value>) -> Result<(), String> {
        command.remove("session");
        if self.timing.is_some() && command.get("type").and_then(Value::as_str) == Some("prompt") {
            self.trace("prompt_received");
        }
        let is_ui_response =
            command.get("type").and_then(Value::as_str) == Some(protocol::EXTENSION_UI_RESPONSE);
        let request = if is_ui_response {
            None
        } else {
            let request = format!("h{}", self.requests.fetch_add(1, Ordering::Relaxed) + 1);
            let original = command.insert("id".into(), json!(request));
            Some((request, original))
        };
        let line = format!("{}\n", Value::Object(command));
        let input = self.input.lock();
        let Some(input) = input.as_ref() else {
            return Err("The session is closing".to_owned());
        };
        let request_key = request.as_ref().map(|(request, _)| request.clone());
        if let Some((request, original)) = request {
            self.state.lock().pending.insert(
                request,
                Pending {
                    client: client.id,
                    id: original,
                },
            );
        }
        input.send(line.into_bytes()).map_err(|_| {
            if let Some(request) = &request_key {
                self.state.lock().pending.remove(request);
            }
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
        if is_plain_event(line) {
            self.emit_line(line);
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
            self.route_response(&wire);
            return;
        }
        self.emit(Value::Object(wire));
    }

    pub(crate) fn on_stderr(&self, text: &str) {
        self.emit(json!({"type": protocol::STDERR, "text": text}));
    }

    pub(crate) fn on_exit(&self, code: i32) {
        let last_cwd = self.cwd();
        let first = {
            let mut state = self.state.lock();
            let first = state.exit_code.is_none();
            if first {
                state.exit_code = Some(code);
            }
            first
        };
        if first {
            *self.cwd.lock() = Cwd::Fixed(last_cwd);
        }
        if first {
            self.emit(json!({"type": protocol::SESSION_CLOSED, "exitCode": code}));
            self.closed.send_replace(Some(code));
        }
    }

    fn route_response(&self, wire: &Map<String, Value>) {
        let Some(request) = wire.get("id").and_then(Value::as_str) else {
            return;
        };
        let mut state = self.state.lock();
        let Some(pending) = state.pending.remove(request) else {
            return;
        };
        let mut routed = wire.clone();
        match pending.id {
            Some(id) => {
                routed.insert("id".into(), id);
            }
            None => {
                routed.remove("id");
            }
        }
        routed.insert("session".into(), json!(self.id));
        if let Some(attachment) = state.attached.get(&pending.client) {
            attachment.client.send(&Value::Object(routed));
        }
    }

    fn emit(&self, event: Value) {
        let Value::Object(mut wire) = event else {
            return;
        };
        let mut state = self.state.lock();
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
        let seq = state.next_seq;
        state.next_seq += 1;
        wire.insert("session".into(), json!(self.id));
        wire.insert("seq".into(), json!(seq));
        let line: Arc<str> = Arc::from(protocol::encode(&Value::Object(wire)));
        Self::publish(&mut state, seq, line);
    }

    fn emit_line(&self, line: &str) {
        let mut state = self.state.lock();
        let seq = state.next_seq;
        state.next_seq += 1;
        let session = serde_json::to_string(&self.id).unwrap_or_default();
        let body = line.strip_suffix('}').unwrap_or(line);
        let separator = if body.ends_with('{') { "" } else { "," };
        let line: Arc<str> = Arc::from(format!(
            "{body}{separator}\"session\":{session},\"seq\":{seq}}}"
        ));
        Self::publish(&mut state, seq, line);
    }

    fn publish(state: &mut State, seq: u64, line: Arc<str>) {
        if state.buffer.len() >= state.capacity {
            state.buffer.pop_front();
        }
        state.buffer.push_back((seq, line.clone()));
        let capacity = state.capacity;
        for attachment in state.attached.values_mut() {
            match &mut attachment.backlog {
                Some(backlog) if backlog.len() >= capacity => attachment.client.kick.cancel(),
                Some(backlog) => backlog.push_back(line.clone()),
                None => attachment.client.send_line(line.clone()),
            }
        }
    }
}

struct EventShape {
    plain: bool,
}

impl<'de> serde::Deserialize<'de> for EventShape {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visit;
        impl<'de> serde::de::Visitor<'de> for Visit {
            type Value = EventShape;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut plain_type = false;
                let mut reserved = false;
                while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
                    match key.as_ref() {
                        "type" => {
                            let kind = map.next_value::<Value>()?;
                            plain_type = kind.as_str().is_some_and(|kind| {
                                kind != "response" && kind != "bash_execution_update"
                            });
                        }
                        "session" | "seq" => {
                            reserved = true;
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                        _ => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(EventShape {
                    plain: plain_type && !reserved,
                })
            }
        }
        deserializer.deserialize_map(Visit)
    }
}

fn is_plain_event(line: &str) -> bool {
    line.ends_with('}') && serde_json::from_str::<EventShape>(line).is_ok_and(|shape| shape.plain)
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

pub(crate) struct ChannelReader {
    receiver: mpsc::UnboundedReceiver<Vec<u8>>,
    chunk: Vec<u8>,
    offset: usize,
}

impl ChannelReader {
    pub(crate) fn new(receiver: mpsc::UnboundedReceiver<Vec<u8>>) -> Self {
        Self {
            receiver,
            chunk: Vec::new(),
            offset: 0,
        }
    }
}

impl AsyncRead for ChannelReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        loop {
            if self.offset < self.chunk.len() {
                let take = (self.chunk.len() - self.offset).min(buf.remaining());
                let start = self.offset;
                buf.put_slice(&self.chunk[start..start + take]);
                self.offset += take;
                return Poll::Ready(Ok(()));
            }
            match self.receiver.poll_recv(cx) {
                Poll::Ready(Some(chunk)) => {
                    self.chunk = chunk;
                    self.offset = 0;
                }
                Poll::Ready(None) => return Poll::Ready(Ok(())),
                Poll::Pending => return Poll::Pending,
            }
        }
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
    fn full_timing_queue_drops_lines_without_stalling_session_io() {
        let (out, lines) = thread_channel::sync_channel(1);
        let timing = Arc::new(TimingWriter {
            out,
            dropped: Arc::default(),
        });
        let (input, mut commands) = mpsc::unbounded_channel();
        let mut session = Session::new("test".to_owned(), Box::new(PathBuf::new), 4, input, false);
        Arc::get_mut(&mut session).unwrap().timing = Some(timing.clone());
        let client = Client {
            id: 1,
            out: mpsc::channel(1).0,
            kick: CancellationToken::new(),
            gone: Arc::default(),
        };
        let prompt = json!({"type": "prompt", "message": "hello"})
            .as_object()
            .unwrap()
            .clone();

        session.forward(&client, prompt).unwrap();
        session.on_output_line(r#"{"type":"agent_settled"}"#);
        assert_eq!(
            serde_json::from_slice::<Value>(&commands.try_recv().unwrap()).unwrap()["message"],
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
