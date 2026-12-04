//! The host: the sessions of one `pixy serve` process and the commands clients send them.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use parking_lot::Mutex;
use pixy_core::{
    config::{expand_tilde_path, get_agent_dir},
    core::{
        output_guard::OutputGuard,
        session_environment::SessionEnvironment,
        session_manager::{SessionInfo, SessionManager},
        tools::file_mutation_queue::FileMutationQueue,
    },
    extensions::codemode::execute::CodemodeWorkerLimiter,
    main::entry::{ServeRuntimeRequest, create_serve_runtime, serve_session_dir},
    modes::rpc::{
        jsonl::{JsonlEvent, JsonlLines},
        rpc_mode::{RpcModeIo, run_rpc_mode},
    },
    utils::shell::DetachedChildTracker,
};
use serde_json::{Map, Value, json};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt},
    sync::{mpsc, watch},
};
use tokio_util::sync::CancellationToken;

use crate::{
    protocol,
    session::{ChannelReader, Client, LineSink, Session, SessionProcess},
};

#[cfg(test)]
#[path = "../tests/internal/product_env.rs"]
mod product_env_tests;

pub const DEFAULT_EVENT_BUFFER: usize = 4096;

pub const DEFAULT_CLIENT_QUEUE: usize = 4096;
const RETAINED_CLOSED_SESSIONS: usize = 32;
const SHUTDOWN_WAIT: Duration = Duration::from_secs(60);

fn stored_summary(info: &SessionInfo, include_text: bool) -> Value {
    let mut summary = json!({
        "path": info.path.to_string_lossy(),
        "id": info.id,
        "cwd": info.cwd.to_string_lossy(),
        "name": info.name,
        "parentSessionPath": info.parent_session_path.as_ref().map(|path| path.to_string_lossy().into_owned()),
        "created": info.created,
        "modified": info.modified,
        "messageCount": info.message_count,
        "firstMessage": info.first_message,
    });
    if include_text && let Value::Object(map) = &mut summary {
        map.insert("allMessagesText".into(), json!(info.all_messages_text));
    }
    summary
}

pub struct HostConfig {
    pub environment: SessionEnvironment,
    pub package_dir: PathBuf,
    pub event_buffer: usize,
    pub client_queue: usize,
    pub trace_timing: bool,
}

impl HostConfig {
    pub fn new(environment: SessionEnvironment, package_dir: PathBuf) -> Self {
        Self {
            environment,
            package_dir,
            event_buffer: DEFAULT_EVENT_BUFFER,
            client_queue: DEFAULT_CLIENT_QUEUE,
            trace_timing: false,
        }
    }
}

pub struct Host {
    config: HostConfig,
    limiter: Arc<CodemodeWorkerLimiter>,
    file_mutation_queue: FileMutationQueue,
    registry: Mutex<Registry>,
    creating: watch::Sender<usize>,
    clients: AtomicU64,
}

#[derive(Default)]
struct Registry {
    closing: bool,
    sessions: Vec<Arc<Session>>,
}

struct Creation<'a>(&'a watch::Sender<usize>);

impl Drop for Creation<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count -= 1);
    }
}

fn reject(client: &Client, command: &Map<String, Value>, message: &str) {
    let mut wire = protocol::failure(command.get("id"), command.get("type"), message);
    if let (Some(session @ Value::String(_)), Value::Object(wire)) =
        (command.get("session"), &mut wire)
    {
        wire.insert("session".into(), session.clone());
    }
    client.send(&wire);
}

impl Host {
    pub fn new(config: HostConfig) -> Arc<Self> {
        Arc::new(Self {
            config,
            limiter: Arc::new(CodemodeWorkerLimiter::new()),
            file_mutation_queue: FileMutationQueue::default(),
            registry: Mutex::new(Registry::default()),
            creating: watch::channel(0).0,
            clients: AtomicU64::new(0),
        })
    }

    pub fn environment(&self) -> &SessionEnvironment {
        &self.config.environment
    }

    pub fn limiter(&self) -> &Arc<CodemodeWorkerLimiter> {
        &self.limiter
    }

    pub fn file_mutation_queue(&self) -> &FileMutationQueue {
        &self.file_mutation_queue
    }

    fn find(&self, id: &str) -> Option<Arc<Session>> {
        self.registry
            .lock()
            .sessions
            .iter()
            .find(|session| session.id() == id)
            .cloned()
    }

    fn evict_closed(&self) {
        let mut registry = self.registry.lock();
        let sessions = &mut registry.sessions;
        let closed = sessions
            .iter()
            .filter(|session| session.exit_code().is_some())
            .count();
        let mut surplus = closed.saturating_sub(RETAINED_CLOSED_SESSIONS);
        sessions.retain(|session| {
            if surplus > 0 && session.exit_code().is_some() {
                surplus -= 1;
                false
            } else {
                true
            }
        });
    }

    /// Stops accepting new sessions, waits for creations already under way, then closes every
    /// session and waits until each has shut down.
    pub async fn shutdown(&self) {
        self.registry.lock().closing = true;
        let mut idle = self.creating.subscribe();
        let _ = tokio::time::timeout(SHUTDOWN_WAIT, idle.wait_for(|count| *count == 0)).await;
        let sessions: Vec<Arc<Session>> = self.registry.lock().sessions.clone();
        let mut waits = Vec::new();
        for session in &sessions {
            session.close();
            let mut closed = session.subscribe_closed();
            waits.push(async move {
                let _ = closed.wait_for(Option::is_some).await;
            });
        }
        let _ = tokio::time::timeout(SHUTDOWN_WAIT, futures::future::join_all(waits)).await;
    }

    fn session_environment(
        &self,
        cwd: &Path,
        overrides: &HashMap<String, String>,
        agent_dir: &Path,
    ) -> SessionEnvironment {
        let template = &self.config.environment;
        let agent_dir_name = template.app_config().env_agent_dir().to_owned();
        let mut vars: HashMap<String, String> = template.env_vars().into_iter().collect();
        vars.insert(agent_dir_name, agent_dir.to_string_lossy().into_owned());
        vars.extend(overrides.clone());
        let home = ["HOME", "USERPROFILE"]
            .iter()
            .filter_map(|name| vars.get(*name))
            .find(|home| !home.is_empty())
            .map_or_else(|| template.home_dir().to_path_buf(), PathBuf::from);
        let lookup = vars.clone();
        SessionEnvironment::new(cwd, home, move |name| lookup.get(name).cloned())
            .with_env_snapshot(vars)
            .with_app_config(template.app_config().clone())
            .with_file_mutation_queue(self.file_mutation_queue.clone())
            .with_tty(false, false)
    }

    async fn create(self: Arc<Self>, client: Client, command: Map<String, Value>) {
        let id = command.get("id");
        {
            let registry = self.registry.lock();
            if registry.closing {
                drop(registry);
                reject(&client, &command, "The host is shutting down");
                return;
            }
            self.creating.send_modify(|count| *count += 1);
        }
        let creation = Creation(&self.creating);
        let outcome = self.try_create(&client, &command).await;
        drop(creation);
        match outcome {
            Ok(session) => session.attach(&client, id, protocol::CREATE, 0),
            Err(message) => reject(&client, &command, &message),
        }
    }

    async fn try_create(
        self: &Arc<Self>,
        client: &Client,
        command: &Map<String, Value>,
    ) -> Result<Arc<Session>, String> {
        let cwd = PathBuf::from(protocol::required_str(command, "cwd")?);
        if !cwd.is_absolute() || !cwd.is_dir() {
            return Err("\"cwd\" must be an existing absolute directory".to_owned());
        }
        let args = match command.get("args") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => items
                .iter()
                .map(|item| item.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
                .ok_or("Invalid command: \"args\" must be an array of strings")?,
            Some(_) => return Err("Invalid command: \"args\" must be an array of strings".into()),
        };
        let overrides = match command.get("env") {
            None | Some(Value::Null) => HashMap::new(),
            Some(Value::Object(vars)) => vars
                .iter()
                .map(|(name, value)| value.as_str().map(|value| (name.clone(), value.to_owned())))
                .collect::<Option<HashMap<_, _>>>()
                .ok_or("Invalid command: \"env\" must map names to strings")?,
            Some(_) => return Err("Invalid command: \"env\" must map names to strings".into()),
        };
        let agent_dir = get_agent_dir(&self.config.environment).map_err(|e| e.to_string())?;
        let environment = self.session_environment(&cwd, &overrides, &agent_dir);
        let children = Arc::new(DetachedChildTracker::default());
        let runtime = create_serve_runtime(ServeRuntimeRequest {
            argv: args,
            environment: environment.clone(),
            package_dir: self.config.package_dir.clone(),
            limiter: self.limiter.clone(),
            detached_children: children.clone(),
        })
        .await?;

        let (input, receiver) = mpsc::unbounded_channel();
        let cwd_runtime = runtime.clone();
        let session = Session::new(
            uuid::Uuid::new_v4().simple().to_string(),
            Box::new(move || {
                cwd_runtime
                    .session()
                    .session_manager()
                    .lock()
                    .get_cwd()
                    .to_owned()
            }),
            self.config.event_buffer,
            input,
            self.config.trace_timing,
        );
        if let Some(warning) = pixy_core::main::entry::extra_ca_warning(&environment) {
            session.on_stderr(&format!("{warning}\n"));
        }
        let line_target = Arc::downgrade(&session);
        let stderr_target = line_target.clone();
        let exit_target = line_target.clone();
        let sink = LineSink::new(
            Box::new(move |line| {
                if let Some(session) = line_target.upgrade() {
                    session.on_output_line(line);
                }
            }),
            Box::new(move |text| {
                if let Some(session) = stderr_target.upgrade() {
                    session.on_stderr(text);
                }
            }),
        );
        let process = SessionProcess {
            on_exit: Box::new(move |code| {
                if let Some(session) = exit_target.upgrade() {
                    session.on_exit(code);
                }
            }),
            children,
            environment,
        };
        let refusal = {
            let mut registry = self.registry.lock();
            if registry.closing {
                Some("The host is shutting down")
            } else if client.is_gone() {
                Some("The client disconnected before the session was ready")
            } else {
                registry.sessions.push(session.clone());
                None
            }
        };
        if let Some(message) = refusal {
            runtime.dispose().await;
            return Err(message.to_owned());
        }
        let keep_alive = session.clone();
        tokio::spawn(async move {
            run_rpc_mode(
                &runtime,
                RpcModeIo {
                    output: OutputGuard::new(Arc::new(sink)),
                    process: Arc::new(process),
                    input: Box::new(ChannelReader::new(receiver)),
                },
            )
            .await;
            keep_alive.on_exit(0);
        });
        Ok(session)
    }

    fn list(&self, client: &Client, id: Option<&Value>) {
        let sessions: Vec<Value> = self
            .registry
            .lock()
            .sessions
            .iter()
            .map(|session| session.summary())
            .collect();
        client.send(&protocol::success(
            id,
            protocol::LIST,
            Some(json!({"sessions": sessions})),
        ));
    }

    async fn list_stored(self: Arc<Self>, client: Client, command: Map<String, Value>) {
        let id = command.get("id");
        match self.try_list_stored(&command).await {
            Ok(sessions) => client.send(&protocol::success(
                id,
                protocol::LIST_STORED,
                Some(json!({"sessions": sessions})),
            )),
            Err(message) => client.send(&protocol::failure(id, command.get("type"), &message)),
        }
    }

    async fn try_list_stored(&self, command: &Map<String, Value>) -> Result<Vec<Value>, String> {
        let all = protocol::optional_bool(command, "all")?;
        let include_text = protocol::optional_bool(command, "includeText")?;
        let cwd = match command.get("cwd") {
            None | Some(Value::Null) => self.config.environment.cwd().to_path_buf(),
            Some(Value::String(text)) => PathBuf::from(text),
            Some(_) => return Err("Invalid command: \"cwd\" must be a string".to_owned()),
        };
        if !cwd.is_absolute() || !cwd.is_dir() {
            return Err("\"cwd\" must be an existing absolute directory".to_owned());
        }
        let agent_dir = get_agent_dir(&self.config.environment).map_err(|e| e.to_string())?;
        let environment = self.session_environment(&cwd, &HashMap::new(), &agent_dir);
        let directory = match command.get("sessionDir") {
            None | Some(Value::Null) => serve_session_dir(&environment)?,
            Some(Value::String(text)) => {
                Some(expand_tilde_path(Path::new(text), &environment).map_err(|e| e.to_string())?)
            }
            Some(_) => return Err("Invalid command: \"sessionDir\" must be a string".to_owned()),
        };
        let infos = if all {
            SessionManager::list_all(&environment, directory.as_deref(), None, None).await
        } else {
            SessionManager::list(&environment, directory.as_deref(), None, None).await
        }
        .map_err(|error| error.to_string())?;
        Ok(infos
            .iter()
            .map(|info| stored_summary(info, include_text))
            .collect())
    }

    fn attach(&self, client: &Client, command: &Map<String, Value>) {
        let id = command.get("id");
        let outcome = (|| {
            let session = self.session_named(command)?;
            let since = protocol::optional_u64(command, "since")?.unwrap_or(0);
            Ok::<_, String>((session, since))
        })();
        match outcome {
            Ok((session, since)) => session.attach(client, id, protocol::ATTACH, since),
            Err(message) => reject(client, command, &message),
        }
    }

    fn detach(&self, client: &Client, command: &Map<String, Value>) {
        let id = command.get("id");
        match self.session_named(command) {
            Ok(session) => {
                let was_attached = session.detach(client.id);
                client.send(&protocol::success(
                    id,
                    protocol::DETACH,
                    Some(json!({"session": session.id(), "detached": was_attached})),
                ));
            }
            Err(message) => reject(client, command, &message),
        }
    }

    fn close(&self, client: &Client, command: &Map<String, Value>) {
        let id = command.get("id");
        match self.session_named(command) {
            Ok(session) => {
                let already_closed = session.exit_code().is_some();
                if already_closed {
                    self.registry
                        .lock()
                        .sessions
                        .retain(|candidate| candidate.id() != session.id());
                } else {
                    session.close();
                }
                client.send(&protocol::success(
                    id,
                    protocol::CLOSE,
                    Some(json!({"session": session.id(), "removed": already_closed})),
                ));
            }
            Err(message) => reject(client, command, &message),
        }
    }

    fn session_named(&self, command: &Map<String, Value>) -> Result<Arc<Session>, String> {
        let name = protocol::required_str(command, "session")?;
        self.find(name)
            .ok_or_else(|| format!("Unknown session: {name}"))
    }

    fn forward(&self, client: &Client, command: Map<String, Value>) {
        let id = command.get("id").cloned();
        let kind = command.get("type").cloned();
        let session = command.get("session").cloned();
        let outcome = (|| {
            let session = self.session_named(&command)?;
            if !session.is_attached(client.id) {
                return Err("Attach to the session before sending it commands".to_owned());
            }
            if session.exit_code().is_some() {
                return Err("The session has ended".to_owned());
            }
            session.forward(client, command)
        })();
        if let Err(message) = outcome {
            let mut wire = protocol::failure(id.as_ref(), kind.as_ref(), &message);
            if let (Some(session), Value::Object(wire)) = (session, &mut wire) {
                wire.insert("session".into(), session);
            }
            client.send(&wire);
        }
    }

    fn handle_line(self: &Arc<Self>, client: &Client, line: &str) {
        let parsed = match serde_json::from_str::<Value>(line) {
            Ok(parsed) => parsed,
            Err(error) => {
                client.send(&protocol::failure(
                    None,
                    Some(&json!("parse")),
                    &format!("Failed to parse command: {error}"),
                ));
                return;
            }
        };
        let Value::Object(command) = parsed else {
            client.send(&protocol::failure(
                None,
                Some(&json!("parse")),
                "Invalid command: a command must be a JSON object",
            ));
            return;
        };
        let kind = command.get("type").and_then(Value::as_str);
        match kind {
            Some(protocol::LIST) => self.list(client, command.get("id")),
            Some(protocol::CREATE) => {
                tokio::spawn(self.clone().create(client.clone(), command));
            }
            Some(protocol::LIST_STORED) => {
                tokio::spawn(self.clone().list_stored(client.clone(), command));
            }
            Some(protocol::ATTACH) => self.attach(client, &command),
            Some(protocol::DETACH) => self.detach(client, &command),
            Some(protocol::CLOSE) => self.close(client, &command),
            Some(other) if other.starts_with(protocol::HOST_PREFIX) => {
                client.send(&protocol::failure(
                    command.get("id"),
                    command.get("type"),
                    &format!("Unknown command: {other}"),
                ));
            }
            _ if command.contains_key("session") => self.forward(client, command),
            _ => client.send(&protocol::failure(
                command.get("id"),
                command.get("type"),
                "Invalid command: a session command needs a \"session\" field",
            )),
        }
        self.evict_closed();
    }

    /// Serves one client until it disconnects. Its sessions keep running.
    pub async fn serve_connection<R, W>(self: Arc<Self>, reader: R, mut writer: W)
    where
        R: AsyncRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        let (out, mut queue) = mpsc::channel::<Arc<str>>(self.config.client_queue.max(1));
        let kick = CancellationToken::new();
        let client = Client {
            id: self.clients.fetch_add(1, Ordering::Relaxed) + 1,
            out,
            kick: kick.clone(),
            gone: Arc::new(AtomicBool::new(false)),
        };
        let writer_kick = kick.clone();
        let writing = tokio::spawn(async move {
            while let Some(line) = queue.recv().await {
                let write = async {
                    writer.write_all(line.as_bytes()).await?;
                    writer.write_all(b"\n").await
                };
                tokio::select! {
                    () = writer_kick.cancelled() => break,
                    written = write => if written.is_err() { break },
                }
            }
            let _ = writer.shutdown().await;
        });
        client.send(&json!({
            "type": protocol::HELLO,
            "protocol": protocol::PROTOCOL_VERSION,
            "client": client.id,
        }));

        let mut lines = JsonlLines::new(reader);
        loop {
            let event = tokio::select! {
                () = kick.cancelled() => break,
                event = lines.next_event() => event,
            };
            match event {
                JsonlEvent::Line(line) => self.handle_line(&client, &line),
                JsonlEvent::End(last) => {
                    if let Some(line) = last {
                        self.handle_line(&client, &line);
                    }
                    break;
                }
            }
        }
        client.gone.store(true, Ordering::SeqCst);
        let sessions: Vec<Arc<Session>> = self.registry.lock().sessions.clone();
        for session in sessions {
            session.detach(client.id);
        }
        drop(client);
        let _ = writing.await;
    }
}
