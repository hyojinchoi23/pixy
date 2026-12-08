use std::{
    collections::HashMap,
    io,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use serde::Deserialize;
use serde_json::{Map, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::{mpsc, oneshot, watch},
    task::JoinHandle,
};

use crate::{
    ClientConfig, ClientError, CommandError, Connector, ConversationErrorCode, PROTOCOL_VERSION,
    client::{ConnectionState, Event, SessionEvent, SessionShared, conversation_key},
};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) type Reply<T> = oneshot::Sender<Result<T, ClientError>>;
pub(crate) type EventSender = mpsc::UnboundedSender<SessionEvent>;

pub(crate) enum Kind {
    Plain,
    Attach {
        events: EventSender,
        since: u64,
        shared: Arc<SessionShared>,
    },
    Detach,
    ShutdownHost(oneshot::Sender<()>),
}

pub(crate) enum Command {
    Request {
        id: String,
        message: Map<String, Value>,
        kind: Kind,
        reply: Reply<Value>,
    },
    Forget(String),
    Subscribe {
        session: String,
        events: EventSender,
        reply: oneshot::Sender<Option<u64>>,
    },
    Shutdown,
}

pub(crate) struct Connection {
    writer: mpsc::UnboundedSender<String>,
    incoming: mpsc::UnboundedReceiver<Incoming>,
    reader: JoinHandle<()>,
    writing: JoinHandle<()>,
}

enum Incoming {
    Line(String),
    PeerClosed,
    WriteFailed,
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.reader.abort();
        self.writing.abort();
    }
}

impl Connection {
    fn send(&self, message: &Map<String, Value>) -> Result<(), io::Error> {
        let mut line = serde_json::to_string(message).map_err(io::Error::other)?;
        line.push('\n');
        self.writer
            .send(line)
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))
    }
}

pub(crate) async fn open(
    connector: &dyn Connector,
    write_timeout: Duration,
) -> Result<Connection, ClientError> {
    let stream = connector.connect().await?;
    let (reader, mut writer) = tokio::io::split(stream);
    let (sender, incoming) = mpsc::unbounded_channel();
    let failed = sender.clone();
    let reader = tokio::spawn(async move {
        let mut reader = BufReader::new(reader);
        let mut buffer = Vec::new();
        loop {
            buffer.clear();
            match reader.read_until(b'\n', &mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if buffer.last() == Some(&b'\n') {
                        buffer.pop();
                    }
                    let line = String::from_utf8_lossy(&buffer).into_owned();
                    if sender.send(Incoming::Line(line)).is_err() {
                        return;
                    }
                }
            }
        }
        let _ = sender.send(Incoming::PeerClosed);
    });
    let (writer_input, mut outgoing) = mpsc::unbounded_channel::<String>();
    let writing = tokio::spawn(async move {
        while let Some(line) = outgoing.recv().await {
            let write = async {
                writer.write_all(line.as_bytes()).await?;
                writer.flush().await
            };
            if !matches!(tokio::time::timeout(write_timeout, write).await, Ok(Ok(()))) {
                break;
            }
        }
        let _ = writer.shutdown().await;
        let _ = failed.send(Incoming::WriteFailed);
    });
    let mut connection = Connection {
        writer: writer_input,
        incoming,
        reader,
        writing,
    };
    let hello = tokio::time::timeout(HANDSHAKE_TIMEOUT, connection.incoming.recv())
        .await
        .map_err(|_| ClientError::Timeout)?;
    let Some(Incoming::Line(line)) = hello else {
        return Err(ClientError::Disconnected);
    };
    let hello: Value = serde_json::from_str(&line)
        .map_err(|error| ClientError::Protocol(format!("hello: {error}")))?;
    if hello["type"] != "host.hello" {
        return Err(ClientError::Protocol(format!(
            "expected host.hello, got {line}"
        )));
    }
    let actual = hello["protocol"]
        .as_u64()
        .ok_or_else(|| ClientError::Protocol("hello without a protocol version".into()))?;
    if actual != PROTOCOL_VERSION {
        return Err(ClientError::VersionMismatch {
            expected: PROTOCOL_VERSION,
            actual,
        });
    }
    Ok(connection)
}

enum Pending {
    Plain(Reply<Value>),
    Attach {
        reply: Reply<Value>,
        events: EventSender,
        since: u64,
        shared: Arc<SessionShared>,
    },
    Detach(Reply<Value>),
    ShutdownHost {
        reply: Reply<Value>,
        closed: oneshot::Sender<()>,
    },
    Resume(String),
}

struct Tracked {
    shared: Arc<SessionShared>,
    subscribers: Vec<EventSender>,
}

impl Tracked {
    fn notify(&mut self, event: &SessionEvent) {
        self.subscribers
            .retain(|subscriber| subscriber.send(event.clone()).is_ok());
    }
}

enum Ended {
    Stopped,
    Lost,
    HostClosed,
}

struct Core {
    pending: HashMap<String, Pending>,
    tracked: HashMap<String, Tracked>,
    resumes: u64,
    host_shutting_down: bool,
    shutdown_waiters: Vec<oneshot::Sender<()>>,
}

pub(crate) async fn run(
    connector: Box<dyn Connector>,
    config: ClientConfig,
    mut connection: Connection,
    mut commands: mpsc::UnboundedReceiver<Command>,
    state: watch::Sender<ConnectionState>,
) {
    let mut core = Core {
        pending: HashMap::new(),
        tracked: HashMap::new(),
        resumes: 0,
        host_shutting_down: false,
        shutdown_waiters: Vec::new(),
    };
    state.send_replace(ConnectionState::Connected);
    let host_closed = loop {
        match core.serve(&mut connection, &mut commands).await {
            Ended::Stopped => break false,
            Ended::HostClosed => break true,
            Ended::Lost => {}
        }
        core.fail_pending();
        core.notify_all(&SessionEvent::Disconnected);
        let Some(policy) = config.reconnect.clone() else {
            break false;
        };
        let mut attempt = 0_u32;
        let mut delay = policy.initial_delay;
        let next = loop {
            attempt += 1;
            if policy.max_attempts.is_some_and(|max| attempt > max) {
                break None;
            }
            state.send_replace(ConnectionState::Reconnecting { attempt });
            match core
                .reconnect(
                    connector.as_ref(),
                    config.write_timeout,
                    &mut commands,
                    delay,
                )
                .await
            {
                Err(()) => break None,
                Ok(Some(fresh)) => break Some(fresh),
                Ok(None) => {}
            }
            delay = (delay * 2).min(policy.max_delay);
        };
        let Some(next) = next else {
            break false;
        };
        connection = next;
        state.send_replace(ConnectionState::Connected);
    };
    core.fail_pending();
    state.send_replace(ConnectionState::Closed);
    if host_closed {
        for closed in core.shutdown_waiters {
            let _ = closed.send(());
        }
    }
}

impl Core {
    async fn serve(
        &mut self,
        connection: &mut Connection,
        commands: &mut mpsc::UnboundedReceiver<Command>,
    ) -> Ended {
        loop {
            tokio::select! {
                command = commands.recv() => match command {
                    None | Some(Command::Shutdown) => return Ended::Stopped,
                    Some(command) => {
                        if self.command(connection, command).is_err() && !self.host_shutting_down {
                            return Ended::Lost;
                        }
                    }
                },
                incoming = connection.incoming.recv() => match incoming {
                    Some(Incoming::Line(line)) => self.line(&line),
                    Some(Incoming::WriteFailed) if self.host_shutting_down => {},
                    Some(Incoming::PeerClosed) if self.host_shutting_down => return Ended::HostClosed,
                    _ => return Ended::Lost,
                },
            }
        }
    }

    fn reject(&mut self, command: Command) -> bool {
        match command {
            Command::Shutdown => return true,
            Command::Request { reply, .. } => {
                let _ = reply.send(Err(ClientError::Disconnected));
            }
            Command::Forget(_) => {}
            Command::Subscribe {
                session,
                events,
                reply,
            } => {
                let _ = reply.send(self.subscribe(&session, events));
            }
        }
        false
    }

    async fn reconnect(
        &mut self,
        connector: &dyn Connector,
        write_timeout: Duration,
        commands: &mut mpsc::UnboundedReceiver<Command>,
        delay: Duration,
    ) -> Result<Option<Connection>, ()> {
        let sleep = tokio::time::sleep(delay);
        tokio::pin!(sleep);
        loop {
            tokio::select! {
                () = &mut sleep => break,
                command = commands.recv() => match command {
                    None => return Err(()),
                    Some(command) => if self.reject(command) { return Err(()) },
                },
            }
        }
        let opening = open(connector, write_timeout);
        tokio::pin!(opening);
        let opened = loop {
            tokio::select! {
                opened = &mut opening => break opened,
                command = commands.recv() => match command {
                    None => return Err(()),
                    Some(command) => if self.reject(command) { return Err(()) },
                },
            }
        };
        let Ok(connection) = opened else {
            return Ok(None);
        };
        if self.resume(&connection).is_err() {
            self.fail_pending();
            return Ok(None);
        }
        while let Ok(command) = commands.try_recv() {
            if self.reject(command) {
                return Err(());
            }
        }
        Ok(Some(connection))
    }

    fn subscribe(&mut self, session: &str, events: EventSender) -> Option<u64> {
        let tracked = self.tracked.get_mut(session)?;
        tracked.subscribers.push(events);
        Some(tracked.shared.last_seq.load(Ordering::Acquire))
    }

    fn command(&mut self, connection: &Connection, command: Command) -> Result<(), ()> {
        match command {
            Command::Request {
                id,
                mut message,
                kind,
                reply,
            } => {
                message.insert("id".into(), Value::String(id.clone()));
                let pending = match kind {
                    Kind::Plain => Pending::Plain(reply),
                    Kind::Detach => Pending::Detach(reply),
                    Kind::ShutdownHost(closed) => Pending::ShutdownHost { reply, closed },
                    Kind::Attach {
                        events,
                        since,
                        shared,
                    } => Pending::Attach {
                        reply,
                        events,
                        since,
                        shared,
                    },
                };
                self.pending.insert(id, pending);
                connection.send(&message).map_err(|_| ())?;
            }
            Command::Forget(id) => {
                self.pending.remove(&id);
            }
            Command::Subscribe {
                session,
                events,
                reply,
            } => {
                let _ = reply.send(self.subscribe(&session, events));
            }
            Command::Shutdown => {}
        }
        Ok(())
    }

    fn resume(&mut self, connection: &Connection) -> Result<(), io::Error> {
        let sessions: Vec<(String, u64)> = self
            .tracked
            .iter()
            .map(|(id, tracked)| (id.clone(), tracked.shared.last_seq.load(Ordering::Acquire)))
            .collect();
        for (session, since) in sessions {
            self.resumes += 1;
            let id = format!("resume{}", self.resumes);
            let mut message = Map::new();
            message.insert("id".into(), Value::String(id.clone()));
            message.insert("type".into(), Value::String("host.attach".into()));
            message.insert("session".into(), Value::String(session.clone()));
            message.insert("since".into(), Value::from(since));
            self.pending.insert(id, Pending::Resume(session));
            connection.send(&message)?;
        }
        Ok(())
    }

    fn line(&mut self, line: &str) {
        let Ok(Value::Object(wire)) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if wire.get("type").and_then(Value::as_str) == Some("response") {
            self.response(&wire);
            return;
        }
        if wire.get("type").and_then(Value::as_str) == Some("host.shutdown") {
            self.host_shutting_down = true;
            return;
        }
        let Some(session) = wire.get("session").and_then(Value::as_str) else {
            return;
        };
        if wire.get("type").and_then(Value::as_str) == Some("host.gap") {
            if let Some(tracked) = self.tracked.get_mut(session)
                && let Some(first_seq) = wire.get("firstSeq").and_then(Value::as_u64)
            {
                tracked.notify(&SessionEvent::Gap { first_seq });
            }
        } else if let Some(seq) = wire.get("seq").and_then(Value::as_u64) {
            let session = session.to_owned();
            self.event(&session, seq, wire);
        }
    }

    fn event(&mut self, session: &str, seq: u64, wire: Map<String, Value>) {
        let Some(tracked) = self.tracked.get_mut(session) else {
            return;
        };
        if seq <= tracked.shared.last_seq.load(Ordering::Acquire) {
            return;
        }
        tracked.shared.last_seq.store(seq, Ordering::Release);
        tracked.notify(&SessionEvent::Event(Event {
            seq,
            body: Value::Object(wire),
        }));
    }

    fn response(&mut self, wire: &Map<String, Value>) {
        let Some(pending) = wire
            .get("id")
            .and_then(Value::as_str)
            .and_then(|id| self.pending.remove(id))
        else {
            return;
        };
        let outcome = if wire.get("success") == Some(&Value::Bool(true)) {
            Ok(Value::Object(wire.clone()))
        } else {
            Err(command_error(wire))
        };
        match pending {
            Pending::Plain(reply) => {
                let _ = reply.send(outcome);
            }
            Pending::ShutdownHost { reply, closed } => {
                if outcome.is_ok() {
                    self.host_shutting_down = true;
                    self.shutdown_waiters.push(closed);
                }
                let _ = reply.send(outcome);
            }
            Pending::Detach(reply) => {
                if let Ok(response) = &outcome
                    && let Some(session) = response["data"]["session"].as_str()
                {
                    self.tracked.remove(session);
                }
                let _ = reply.send(outcome);
            }
            Pending::Attach {
                reply,
                events,
                since,
                shared,
            } => {
                let outcome = outcome.and_then(|response| {
                    let session = response["data"]["session"]
                        .as_str()
                        .ok_or_else(|| {
                            ClientError::Protocol("attach response without session".into())
                        })?
                        .to_owned();
                    if self.tracked.contains_key(&session) {
                        return Err(ClientError::AlreadyAttached(session));
                    }
                    shared.last_seq.store(since, Ordering::Release);
                    self.tracked.insert(
                        session,
                        Tracked {
                            shared,
                            subscribers: vec![events],
                        },
                    );
                    Ok(response)
                });
                let _ = reply.send(outcome);
            }
            Pending::Resume(session) => match outcome {
                Ok(response) => {
                    if let Some(tracked) = self.tracked.get_mut(&session) {
                        tracked.notify(&SessionEvent::Reconnected);
                        if response["data"]["gap"] == Value::Bool(true) {
                            let first_seq = response["data"]["firstSeq"].as_u64().unwrap_or(0);
                            tracked.notify(&SessionEvent::Gap { first_seq });
                        }
                    }
                }
                Err(_) => {
                    if let Some(mut tracked) = self.tracked.remove(&session) {
                        tracked.notify(&SessionEvent::Lost);
                    }
                }
            },
        }
    }

    fn fail_pending(&mut self) {
        for (_, pending) in self.pending.drain() {
            match pending {
                Pending::Plain(reply)
                | Pending::Detach(reply)
                | Pending::Attach { reply, .. }
                | Pending::ShutdownHost { reply, .. } => {
                    let _ = reply.send(Err(ClientError::Disconnected));
                }
                Pending::Resume(_) => {}
            }
        }
    }

    fn notify_all(&mut self, event: &SessionEvent) {
        for tracked in self.tracked.values_mut() {
            tracked.notify(event);
        }
    }
}

fn command_error(wire: &Map<String, Value>) -> ClientError {
    let message = wire
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("the command failed")
        .to_owned();
    let key = wire.get("key").and_then(|key| conversation_key(key).ok());
    let data = wire.get("data").unwrap_or(&Value::Null);
    let error_code = wire.get("code").and_then(Value::as_str);
    if error_code == Some("too_many_pending") {
        return ClientError::TooManyPending { message };
    }
    if error_code == Some("already_resolved") {
        return match data["requestId"].as_str() {
            Some(request_id) => ClientError::AlreadyResolved {
                request_id: request_id.to_owned(),
                key,
                message,
            },
            None => ClientError::Protocol("missing requestId for already_resolved".to_owned()),
        };
    }
    let current = &data["current"];
    let Some(code) = wire
        .get("code")
        .and_then(|code| ConversationErrorCode::deserialize(code).ok())
    else {
        return ClientError::Command(CommandError {
            message,
            key,
            current: conversation_key(current).ok(),
        });
    };
    match conversation_key(current) {
        Ok(current) => ClientError::Conversation {
            code,
            current,
            key,
            message,
        },
        Err(error) => error,
    }
}
