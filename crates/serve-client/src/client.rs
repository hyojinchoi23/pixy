use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot, watch};

use crate::{
    ClientError, CommandError, Connector, SocketConnector,
    driver::{self, Command, EventSender, Kind},
};

/// How the client retries after the connection drops.
#[derive(Clone, Debug)]
pub struct ReconnectPolicy {
    pub initial_delay: Duration,
    pub max_delay: Duration,
    /// Consecutive failed attempts before the client gives up and closes. `None` retries forever.
    pub max_attempts: Option<u32>,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            initial_delay: Duration::from_millis(100),
            max_delay: Duration::from_secs(2),
            max_attempts: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ClientConfig {
    pub request_timeout: Duration,
    /// How long one line may take to reach the socket before the connection is dropped and
    /// reconnected.
    pub write_timeout: Duration,
    /// `None` makes a lost connection final.
    pub reconnect: Option<ReconnectPolicy>,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            request_timeout: Duration::from_secs(60),
            write_timeout: Duration::from_secs(15),
            reconnect: Some(ReconnectPolicy::default()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionState {
    Connected,
    Reconnecting { attempt: u32 },
    Closed,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationKey {
    pub conversation_id: String,
    pub generation: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SessionSnapshot {
    pub key: ConversationKey,
    pub snapshot_seq: u64,
    pub messages: Vec<Value>,
    pub state: Value,
    pub active_turn: Option<Value>,
    pub queue: Value,
    pub pending_ui_requests: Vec<Value>,
}

/// One numbered event of a session: the host's JSON line with `session` and `seq` included.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub seq: u64,
    pub body: Value,
}

impl Event {
    /// The event's `type`, such as `agent_end` or `host.session_closed`.
    pub fn kind(&self) -> &str {
        self.body["type"].as_str().unwrap_or_default()
    }

    pub fn key(&self) -> Option<ConversationKey> {
        ConversationKey::deserialize(&self.body["key"]).ok()
    }
}

/// What an [`EventStream`] yields: session events in order, and notices about the connection.
#[derive(Clone, Debug, PartialEq)]
pub enum SessionEvent {
    Event(Event),
    /// The connection dropped. The client is trying to reconnect.
    Disconnected,
    /// The connection is back and the session was re-attached. Missed events follow.
    Reconnected,
    /// After a reconnect the host no longer holds the events between the last one seen and
    /// `first_seq`. Read the state again with `get_state` or `get_messages`.
    Gap {
        first_seq: u64,
    },
    /// The host no longer has this session (it restarted). The stream ends after this.
    Lost,
}

/// Receives the events of one session. It ends when the session is detached or the client closes.
pub struct EventStream {
    receiver: mpsc::UnboundedReceiver<SessionEvent>,
}

impl EventStream {
    pub async fn next(&mut self) -> Option<SessionEvent> {
        self.receiver.recv().await
    }

    pub fn try_next(&mut self) -> Option<SessionEvent> {
        self.receiver.try_recv().ok()
    }
}

struct PendingRequest<'a> {
    commands: &'a mpsc::UnboundedSender<Command>,
    id: Option<String>,
}

impl Drop for PendingRequest<'_> {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            let _ = self.commands.send(Command::Forget(id));
        }
    }
}

pub(crate) struct SessionShared {
    pub(crate) last_seq: AtomicU64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionState {
    Running,
    Closed,
}

impl SessionState {
    fn parse(text: Option<&str>) -> Result<Self, ClientError> {
        match text {
            Some("running") => Ok(Self::Running),
            Some("closed") => Ok(Self::Closed),
            other => Err(ClientError::Protocol(format!("session state {other:?}"))),
        }
    }
}

/// A session the host holds right now (`host.list`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSummary {
    pub session: String,
    pub cwd: PathBuf,
    pub key: ConversationKey,
    pub session_file: Option<PathBuf>,
    pub title: Option<String>,
    pub state: SessionState,
    pub exit_code: Option<i32>,
    pub last_seq: u64,
    pub attached: u64,
}

/// A saved session file (`host.list_stored`), the same information as `SessionManager.list`.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredSession {
    pub path: PathBuf,
    pub id: String,
    pub cwd: PathBuf,
    pub name: Option<String>,
    pub parent_session_path: Option<PathBuf>,
    pub created: Option<i64>,
    pub modified: i64,
    pub message_count: u64,
    pub first_message: String,
    /// Present only when [`StoredQuery::include_text`] was set.
    pub all_messages_text: Option<String>,
}

/// Which saved sessions to list.
#[derive(Clone, Debug, Default)]
pub struct StoredQuery {
    /// Sessions of this project directory. The host's own directory when `None`.
    pub cwd: Option<PathBuf>,
    /// Every project's sessions instead of one project's.
    pub all: bool,
    /// Include each session's full message text.
    pub include_text: bool,
}

/// What `host.create` needs: the project directory and the arguments `pixy` would take.
#[derive(Clone)]
pub struct CreateOptions {
    cwd: PathBuf,
    args: Vec<String>,
    env: Vec<(String, String)>,
}

impl std::fmt::Debug for CreateOptions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = self.env.iter().map(|(name, _)| name.as_str()).collect();
        formatter
            .debug_struct("CreateOptions")
            .field("cwd", &self.cwd)
            .field("arg_count", &self.args.len())
            .field("env_names", &names)
            .finish()
    }
}

impl CreateOptions {
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            args: Vec::new(),
            env: Vec::new(),
        }
    }

    /// Command-line arguments such as `--model`, `--session <path>` or `--continue`.
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args = args.into_iter().map(Into::into).collect();
        self
    }

    /// Environment variables for this session only; they override the host's.
    pub fn env(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((name.into(), value.into()));
        self
    }

    fn message(&self) -> Map<String, Value> {
        let mut message = Map::new();
        message.insert("type".into(), "host.create".into());
        message.insert("cwd".into(), self.cwd.to_string_lossy().into_owned().into());
        message.insert("args".into(), self.args.clone().into());
        if !self.env.is_empty() {
            let env: Map<String, Value> = self
                .env
                .iter()
                .map(|(name, value)| (name.clone(), Value::String(value.clone())))
                .collect();
            message.insert("env".into(), Value::Object(env));
        }
        message
    }
}

/// What the host reported when the session was attached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachInfo {
    pub cwd: PathBuf,
    pub key: ConversationKey,
    pub session_file: Option<PathBuf>,
    pub title: Option<String>,
    pub state: SessionState,
    pub first_seq: u64,
    pub last_seq: u64,
    pub is_streaming: bool,
    pub pending_ui_request_count: u64,
    /// Events after the requested `since` were dropped from the host's buffer.
    pub gap: bool,
}

struct Shared {
    commands: mpsc::UnboundedSender<Command>,
    state: watch::Receiver<ConnectionState>,
    ids: AtomicU64,
    config: ClientConfig,
}

/// A connection to `pixy serve`. Cloning is cheap; clones share the connection.
#[derive(Clone)]
pub struct Client {
    shared: Arc<Shared>,
}

impl Client {
    /// Connects to the host listening at `endpoint` (see [`crate::endpoint_in`]) with the
    /// default configuration. Needs a running tokio runtime.
    pub async fn connect(endpoint: impl Into<PathBuf>) -> Result<Self, ClientError> {
        Self::connect_with(SocketConnector::new(endpoint), ClientConfig::default()).await
    }

    /// Connects through `connector`. It fails if the first connection cannot be made; later
    /// disconnects are retried according to `config.reconnect`.
    pub async fn connect_with(
        connector: impl Connector,
        config: ClientConfig,
    ) -> Result<Self, ClientError> {
        let connector: Box<dyn Connector> = Box::new(connector);
        let connection = driver::open(connector.as_ref(), config.write_timeout).await?;
        let (commands, receiver) = mpsc::unbounded_channel();
        let (state_sender, state) = watch::channel(ConnectionState::Connected);
        tokio::spawn(driver::run(
            connector,
            config.clone(),
            connection,
            receiver,
            state_sender,
        ));
        Ok(Self {
            shared: Arc::new(Shared {
                commands,
                state,
                ids: AtomicU64::new(0),
                config,
            }),
        })
    }

    pub fn state(&self) -> ConnectionState {
        *self.shared.state.borrow()
    }

    /// A receiver that changes whenever the connection state does.
    pub fn watch_state(&self) -> watch::Receiver<ConnectionState> {
        self.shared.state.clone()
    }

    /// Stops the connection. Sessions keep running on the host; every stream ends.
    pub fn shutdown(&self) {
        let _ = self.shared.commands.send(Command::Shutdown);
    }

    pub async fn shutdown_host(&self) -> Result<(), ClientError> {
        let (closed, wait) = oneshot::channel();
        let mut message = Map::new();
        message.insert("type".into(), "host.shutdown".into());
        self.request_as(message, Kind::ShutdownHost(closed)).await?;
        wait.await.map_err(|_| ClientError::Closed)
    }

    /// Sends a host or session command and waits for its response. `message` needs a `type`;
    /// the client sets `id`. Returns the whole response object on success.
    pub async fn request(&self, message: Map<String, Value>) -> Result<Value, ClientError> {
        self.request_as(message, Kind::Plain).await
    }

    async fn request_as(
        &self,
        message: Map<String, Value>,
        kind: Kind,
    ) -> Result<Value, ClientError> {
        match self.state() {
            ConnectionState::Connected => {}
            ConnectionState::Reconnecting { .. } => return Err(ClientError::Disconnected),
            ConnectionState::Closed => return Err(ClientError::Closed),
        }
        let prompt_reply = matches!(
            message.get("type").and_then(Value::as_str),
            Some("host.list" | "host.attach" | "host.detach" | "host.close" | "host.shutdown")
        );
        let id = format!("c{}", self.shared.ids.fetch_add(1, Ordering::Relaxed) + 1);
        let (reply, answer) = oneshot::channel();
        self.shared
            .commands
            .send(Command::Request {
                id: id.clone(),
                message,
                kind,
                reply,
            })
            .map_err(|_| ClientError::Closed)?;
        let mut pending = PendingRequest {
            commands: &self.shared.commands,
            id: Some(id),
        };
        let outcome = if prompt_reply {
            tokio::time::timeout(self.shared.config.request_timeout, answer)
                .await
                .map_err(|_| ClientError::Timeout)?
        } else {
            answer.await
        };
        pending.id = None;
        outcome.map_err(|_| ClientError::Closed)?
    }

    async fn host(&self, kind: &str, fields: Map<String, Value>) -> Result<Value, ClientError> {
        let mut message = Map::new();
        message.insert("type".into(), kind.into());
        message.extend(fields);
        self.request(message).await
    }

    /// The sessions the host holds right now.
    pub async fn list(&self) -> Result<Vec<SessionSummary>, ClientError> {
        let response = self.host("host.list", Map::new()).await?;
        sessions_of(&response)?
            .iter()
            .map(|entry| {
                Ok(SessionSummary {
                    session: string(entry, "session")?,
                    cwd: PathBuf::from(string(entry, "cwd")?),
                    key: conversation_key(&entry["key"])?,
                    session_file: entry["sessionFile"].as_str().map(PathBuf::from),
                    title: entry["title"].as_str().map(str::to_owned),
                    state: SessionState::parse(entry["state"].as_str())?,
                    exit_code: entry["exitCode"].as_i64().map(|code| code as i32),
                    last_seq: number(entry, "lastSeq")?,
                    attached: number(entry, "attached")?,
                })
            })
            .collect()
    }

    /// The saved session files, newest first.
    pub async fn list_stored(&self, query: StoredQuery) -> Result<Vec<StoredSession>, ClientError> {
        let mut fields = Map::new();
        if let Some(cwd) = &query.cwd {
            fields.insert("cwd".into(), cwd.to_string_lossy().into_owned().into());
        }
        fields.insert("all".into(), query.all.into());
        fields.insert("includeText".into(), query.include_text.into());
        let response = self.host("host.list_stored", fields).await?;
        sessions_of(&response)?
            .iter()
            .map(|entry| {
                Ok(StoredSession {
                    path: PathBuf::from(string(entry, "path")?),
                    id: string(entry, "id")?,
                    cwd: PathBuf::from(string(entry, "cwd")?),
                    name: entry["name"].as_str().map(str::to_owned),
                    parent_session_path: entry["parentSessionPath"].as_str().map(PathBuf::from),
                    created: entry["created"].as_i64(),
                    modified: entry["modified"].as_i64().ok_or_else(|| {
                        ClientError::Protocol("stored session without modified".into())
                    })?,
                    message_count: number(entry, "messageCount")?,
                    first_message: string(entry, "firstMessage")?,
                    all_messages_text: entry["allMessagesText"].as_str().map(str::to_owned),
                })
            })
            .collect()
    }

    /// Starts a session on the host and follows it.
    pub async fn create(
        &self,
        options: CreateOptions,
    ) -> Result<(Session, EventStream), ClientError> {
        self.attach_with(options.message(), 0).await
    }

    /// Follows a session the host already holds. `since` is the last `seq` already seen; the
    /// host replays what it still has after it. `None` replays everything it kept.
    pub async fn attach(
        &self,
        session: &str,
        since: Option<u64>,
        expected_conversation_id: Option<&str>,
    ) -> Result<(Session, EventStream), ClientError> {
        let since = since.unwrap_or(0);
        let mut message = Map::new();
        message.insert("type".into(), "host.attach".into());
        message.insert("session".into(), session.into());
        message.insert("since".into(), since.into());
        if let Some(expected) = expected_conversation_id {
            message.insert("expectedConversationId".into(), expected.into());
        }
        self.attach_with(message, since).await
    }

    async fn attach_with(
        &self,
        message: Map<String, Value>,
        since: u64,
    ) -> Result<(Session, EventStream), ClientError> {
        let (events, receiver) = mpsc::unbounded_channel();
        let shared = Arc::new(SessionShared {
            last_seq: AtomicU64::new(since),
        });
        let response = self
            .request_as(
                message,
                Kind::Attach {
                    events,
                    since,
                    shared: shared.clone(),
                },
            )
            .await?;
        let data = &response["data"];
        let info = AttachInfo {
            cwd: PathBuf::from(string(data, "cwd")?),
            key: conversation_key(&data["key"])?,
            session_file: data["sessionFile"].as_str().map(PathBuf::from),
            title: data["title"].as_str().map(str::to_owned),
            state: SessionState::parse(data["state"].as_str())?,
            first_seq: number(data, "firstSeq")?,
            last_seq: number(data, "lastSeq")?,
            is_streaming: data["isStreaming"]
                .as_bool()
                .ok_or_else(|| ClientError::Protocol("missing boolean field isStreaming".into()))?,
            pending_ui_request_count: number(data, "pendingUiRequestCount")?,
            gap: data["gap"].as_bool().unwrap_or(false),
        };
        let session = Session {
            client: self.clone(),
            id: string(data, "session")?,
            info,
            shared,
        };
        Ok((session, EventStream { receiver }))
    }
}

/// A session this client follows.
#[derive(Clone)]
pub struct Session {
    client: Client,
    id: String,
    info: AttachInfo,
    shared: Arc<SessionShared>,
}

struct ConversationRequest<'a, I> {
    kind: &'a str,
    session: &'a str,
    expected: &'a ConversationKey,
    arguments: I,
}

impl<I> ConversationRequest<'_, I>
where
    I: IntoIterator<Item = (&'static str, Value)>,
{
    fn into_message(self) -> Map<String, Value> {
        let mut message = Map::new();
        message.insert("type".into(), self.kind.into());
        message.insert("session".into(), self.session.into());
        message.extend(
            self.arguments
                .into_iter()
                .filter(|(name, _)| !matches!(*name, "type" | "session" | "id" | "expected"))
                .map(|(name, value)| (name.into(), value)),
        );
        message.insert("expected".into(), json!(self.expected));
        message
    }
}

impl Session {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn cwd(&self) -> &std::path::Path {
        &self.info.cwd
    }

    /// What the host said when this client attached.
    pub fn attach_info(&self) -> &AttachInfo {
        &self.info
    }

    /// The `seq` of the last event delivered to the streams of this session.
    pub fn last_seq(&self) -> u64 {
        self.shared.last_seq.load(Ordering::Acquire)
    }

    pub async fn request<I>(
        &self,
        kind: &str,
        expected: &ConversationKey,
        fields: I,
    ) -> Result<Value, ClientError>
    where
        I: IntoIterator<Item = (&'static str, Value)>,
    {
        let request = ConversationRequest {
            kind,
            session: &self.id,
            expected,
            arguments: fields,
        };
        self.client.request(request.into_message()).await
    }

    pub async fn send<I>(
        &self,
        kind: &str,
        expected: &ConversationKey,
        fields: I,
    ) -> Result<(), ClientError>
    where
        I: IntoIterator<Item = (&'static str, Value)>,
    {
        self.request(kind, expected, fields).await.map(|_| ())
    }

    pub async fn snapshot(&self) -> Result<SessionSnapshot, ClientError> {
        let mut response = self.client.request(self.message("get_messages")).await?;
        let outer_key = response
            .get("key")
            .filter(|key| !key.is_null())
            .ok_or_else(|| ClientError::Protocol("snapshot response is missing key".into()))?;
        let inner_key = response["data"]
            .get("key")
            .filter(|key| !key.is_null())
            .ok_or_else(|| ClientError::Protocol("snapshot response is missing data.key".into()))?;
        if outer_key != inner_key {
            return Err(ClientError::Protocol(
                "snapshot response key does not match data.key".into(),
            ));
        }
        serde_json::from_value(response["data"].take())
            .map_err(|error| ClientError::Protocol(format!("invalid snapshot: {error}")))
    }

    fn message(&self, kind: &str) -> Map<String, Value> {
        let mut message = Map::new();
        message.insert("type".into(), kind.into());
        message.insert("session".into(), self.id.clone().into());
        message
    }

    /// Another stream of this session's events from now on.
    pub async fn events(&self) -> Result<EventStream, ClientError> {
        let (events, receiver): (EventSender, _) = mpsc::unbounded_channel();
        let (reply, answer) = oneshot::channel();
        self.client
            .shared
            .commands
            .send(Command::Subscribe {
                session: self.id.clone(),
                events,
                reply,
            })
            .map_err(|_| ClientError::Closed)?;
        match answer.await {
            Ok(Some(_)) => Ok(EventStream { receiver }),
            Ok(None) => Err(ClientError::Command(CommandError {
                message: format!("Session {} is not attached", self.id),
                key: None,
                current: None,
            })),
            Err(_) => Err(ClientError::Closed),
        }
    }

    /// Stops following the session. It keeps running on the host. Streams end.
    pub async fn detach(&self) -> Result<(), ClientError> {
        let mut message = Map::new();
        message.insert("type".into(), "host.detach".into());
        message.insert("session".into(), self.id.clone().into());
        self.client.request_as(message, Kind::Detach).await?;
        Ok(())
    }

    /// Ends the session on the host. A `host.session_closed` event follows.
    pub async fn close(&self) -> Result<(), ClientError> {
        let mut message = Map::new();
        message.insert("type".into(), "host.close".into());
        message.insert("session".into(), self.id.clone().into());
        self.client.request(message).await?;
        Ok(())
    }
}

pub(crate) fn conversation_key(value: &Value) -> Result<ConversationKey, ClientError> {
    ConversationKey::deserialize(value)
        .map_err(|error| ClientError::Protocol(format!("invalid conversation key: {error}")))
}

fn sessions_of(response: &Value) -> Result<&Vec<Value>, ClientError> {
    response["data"]["sessions"]
        .as_array()
        .ok_or_else(|| ClientError::Protocol("response without a session list".into()))
}

fn string(value: &Value, key: &str) -> Result<String, ClientError> {
    value[key]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| ClientError::Protocol(format!("missing text field {key}")))
}

fn number(value: &Value, key: &str) -> Result<u64, ClientError> {
    value[key]
        .as_u64()
        .ok_or_else(|| ClientError::Protocol(format!("missing number field {key}")))
}
