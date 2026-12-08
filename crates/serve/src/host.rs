//! The host: the sessions of one `pixy serve` process and the commands clients send them.

use std::{
    collections::HashMap,
    panic::AssertUnwindSafe,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};

use futures::FutureExt;
use parking_lot::Mutex;
use pixy_core::{
    config::{expand_tilde_path, get_agent_dir},
    core::{
        session_environment::SessionEnvironment,
        session_manager::{SessionInfo, SessionManager},
        tools::file_mutation_queue::FileMutationQueue,
    },
    extensions::codemode::execute::CodemodeWorkerLimiter,
    main::entry::{ServeRuntimeRequest, create_serve_runtime, serve_session_dir},
    modes::{
        print_mode::PrintModeProcess,
        rpc::{
            jsonl::{JsonlEvent, JsonlLines},
            rpc_mode::{RpcRequest, run_hosted_rpc_mode},
        },
    },
    utils::shell::DetachedChildTracker,
};
use serde_json::{Map, Value, json};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt},
    sync::{Semaphore, mpsc, watch},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    protocol,
    session::{
        BeforeAcceptance, BeforeSnapshotResponse, Client, Conversation, Output, Session,
        SessionProcess, TimingClock, WireLine,
    },
};

#[cfg(test)]
#[path = "../tests/internal/product_env.rs"]
mod product_env_tests;

#[cfg(test)]
#[path = "../tests/internal/prompt_panic.rs"]
mod prompt_panic_tests;

pub const DEFAULT_EVENT_BUFFER: usize = 4096;

pub const DEFAULT_CLIENT_QUEUE: usize = 4096;
const MAX_PENDING_RESPONSES: usize = 32;
const MAX_PENDING_UI_RESPONSES: usize = 4;
const RETAINED_CLOSED_SESSIONS: usize = 32;
pub(crate) const SHUTDOWN_WAIT: Duration = Duration::from_secs(60);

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
    pub session_id_provider: Arc<dyn Fn() -> Uuid + Send + Sync>,
    pub timing_clock: TimingClock,
    #[doc(hidden)]
    pub before_acceptance: Option<BeforeAcceptance>,
    #[doc(hidden)]
    pub before_snapshot_response: Option<BeforeSnapshotResponse>,
    #[cfg(test)]
    before_rpc: Option<fn(&pixy_core::core::agent_session::AgentSession)>,
}

impl HostConfig {
    pub fn new(environment: SessionEnvironment, package_dir: PathBuf) -> Self {
        Self {
            environment,
            package_dir,
            event_buffer: DEFAULT_EVENT_BUFFER,
            client_queue: DEFAULT_CLIENT_QUEUE,
            trace_timing: false,
            session_id_provider: Arc::new(system_host_session_id),
            timing_clock: Arc::new(system_timing_clock),
            before_acceptance: None,
            before_snapshot_response: None,
            #[cfg(test)]
            before_rpc: None,
        }
    }
}

fn system_host_session_id() -> Uuid {
    Uuid::new_v4()
}

fn system_timing_clock() -> SystemTime {
    SystemTime::now()
}

pub struct Host {
    config: HostConfig,
    limiter: Arc<CodemodeWorkerLimiter>,
    file_mutation_queue: FileMutationQueue,
    registry: Mutex<Registry>,
    creating: watch::Sender<usize>,
    clients: AtomicU64,
    pub(crate) shutdown_requested: CancellationToken,
    pub(crate) shutdown_complete: CancellationToken,
}

#[derive(Default)]
struct Registry {
    sessions: Vec<Arc<Session>>,
}

impl Registry {
    fn find(&self, id: &str) -> Option<&Arc<Session>> {
        self.sessions.iter().find(|session| session.id() == id)
    }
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
            shutdown_requested: CancellationToken::new(),
            shutdown_complete: CancellationToken::new(),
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
        self.registry.lock().find(id).cloned()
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

    pub(crate) fn request_shutdown(&self) {
        let _registry = self.registry.lock();
        self.shutdown_requested.cancel();
    }

    /// Stops accepting new sessions, waits for creations already under way, then closes every
    /// session and waits until each has shut down.
    pub async fn shutdown(&self) {
        self.request_shutdown();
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
            .with_host_sources_from(template)
            .with_env_snapshot(vars)
            .with_app_config(template.app_config().clone())
            .with_file_mutation_queue(self.file_mutation_queue.clone())
            .with_tty(false, false)
    }

    async fn create(self: Arc<Self>, client: Client, command: Map<String, Value>) {
        let id = command.get("id");
        {
            let registry = self.registry.lock();
            if self.shutdown_requested.is_cancelled() {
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
            Ok(session) => session.attach(&client, id, protocol::CREATE, 0, None),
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

        runtime.set_require_expected_conversation(true);
        let (input, receiver) = mpsc::unbounded_channel();
        let agent_session = runtime.session();
        #[cfg(test)]
        if let Some(before_rpc) = self.config.before_rpc {
            before_rpc(&agent_session);
        }
        let mut conversation = Conversation::new(runtime.conversation_key(), &agent_session)?;
        conversation.bind_history(&agent_session);
        let session = Session::new(
            (self.config.session_id_provider)().simple().to_string(),
            Some(conversation),
            self.config.event_buffer,
            input,
            self.config
                .trace_timing
                .then(|| self.config.timing_clock.clone()),
            self.config.before_acceptance.clone(),
            self.config.before_snapshot_response.clone(),
        );
        if let Some(warning) = pixy_core::main::entry::extra_ca_warning(&environment) {
            session.on_stderr(&format!("{warning}\n"));
        }
        let exit_target = Arc::downgrade(&session);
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
            if self.shutdown_requested.is_cancelled() {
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
            let process = Arc::new(process);
            let run = run_hosted_rpc_mode(&runtime, process.clone(), receiver, keep_alive.clone());
            let code = match AssertUnwindSafe(run).catch_unwind().await {
                Ok(code) => code,
                Err(_) => {
                    let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                        process.kill_tracked_detached_children();
                        runtime.session().dispose();
                    }));
                    1
                }
            };
            keep_alive.on_exit(code);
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
        let registry = self.registry.lock();
        if self.shutdown_requested.is_cancelled() {
            reject(client, command, "The host is shutting down");
            return;
        }
        let outcome = (|| {
            let name = protocol::required_str(command, "session")?;
            let session = registry
                .find(name)
                .ok_or_else(|| format!("Unknown session: {name}"))?;
            let since = protocol::optional_u64(command, "since")?.unwrap_or(0);
            let expected = match command.get("expectedConversationId") {
                None | Some(Value::Null) => None,
                Some(_) => Some(protocol::required_str(command, "expectedConversationId")?),
            };
            Ok::<_, String>((session, since, expected))
        })();
        match outcome {
            Ok((session, since, expected)) => {
                session.attach(client, id, protocol::ATTACH, since, expected)
            }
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
        let session = command.get("session").cloned();
        let request = match RpcRequest::decode(command) {
            Ok(request) => request,
            Err(mut wire) => {
                wire["code"] = json!("unknown_command");
                if let Some(session) = session {
                    wire["session"] = session;
                }
                client.send(&wire);
                return;
            }
        };
        let id = request.id.clone();
        let kind = Value::from(request.command.name());
        if session.is_none() {
            client.send(&protocol::failure(
                id.as_ref(),
                Some(&kind),
                "Invalid command: a session command needs a \"session\" field",
            ));
            return;
        }
        let resolved = match request.session.as_ref().and_then(Value::as_str) {
            Some(name) => self
                .find(name)
                .ok_or_else(|| format!("Unknown session: {name}")),
            None => Err("Invalid command: \"session\" must be a string".to_owned()),
        };
        let outcome = (|| {
            let session = resolved.as_ref().map_err(Clone::clone)?;
            if !session.is_attached(client.id) {
                return Err("Attach to the session before sending it commands".to_owned());
            }
            if session.exit_code().is_some() {
                return Err("The session has ended".to_owned());
            }
            session.forward(client, request)
        })();
        if let Err(message) = outcome {
            let mut wire = protocol::failure(id.as_ref(), Some(&kind), &message);
            if let (Some(session), Value::Object(wire)) = (session, &mut wire) {
                wire.insert("session".into(), session);
            }
            if let Ok(session) = resolved
                && let Some(key) = session.conversation_key()
            {
                wire["key"] = json!(key);
            }
            client.send(&wire);
        }
    }

    async fn handle_line(self: &Arc<Self>, client: &Client, line: &str) {
        let parsed = serde_json::from_str::<Value>(line);
        let command = parsed.as_ref().ok().and_then(Value::as_object);
        let id = command.and_then(|command| command.get("id"));
        let kind = command.and_then(|command| command.get("type"));
        if kind.and_then(Value::as_str) == Some(protocol::SHUTDOWN) {
            let response = protocol::success(id, protocol::SHUTDOWN, None);
            let written = client.send_confirmed(&response);
            self.request_shutdown();
            let _ = written.await;
            return;
        }
        let answers_open_question = kind.and_then(Value::as_str)
            == Some(protocol::EXTENSION_UI_RESPONSE)
            && command.is_some_and(|command| {
                let Some(request_id) = command.get("requestId").and_then(Value::as_str) else {
                    return false;
                };
                self.session_named(command)
                    .is_ok_and(|session| session.has_open_ui_request(client.id, request_id))
            });
        let Some(request_client) = client.reserve_response(answers_open_question) else {
            let mut wire =
                protocol::failure(id, kind, "Too many pending responses on this connection");
            wire["code"] = json!(protocol::TOO_MANY_PENDING);
            if let Some(session @ Value::String(_)) =
                command.and_then(|command| command.get("session"))
            {
                wire["session"] = session.clone();
            }
            let _ = client.send_confirmed(&wire).await;
            return;
        };
        let client = &request_client;
        let parsed = match parsed {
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
                let mut wire = protocol::failure(
                    command.get("id"),
                    command.get("type"),
                    &format!("Unknown command: {other}"),
                );
                wire["code"] = json!("unknown_command");
                client.send(&wire);
            }
            _ => self.forward(client, command),
        }
        self.evict_closed();
    }

    /// Serves one client until it disconnects. Its sessions keep running.
    pub async fn serve_connection<R, W>(self: Arc<Self>, reader: R, mut writer: W)
    where
        R: AsyncRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        let (out, mut queue) = mpsc::unbounded_channel();
        let kick = CancellationToken::new();
        let _kick_on_drop = kick.clone().drop_guard();
        let client = Client {
            id: self.clients.fetch_add(1, Ordering::Relaxed) + 1,
            out,
            event_slots: Arc::new(Semaphore::new(self.config.client_queue.max(1))),
            response_slots: Arc::new(Semaphore::new(MAX_PENDING_RESPONSES)),
            ui_response_slots: Arc::new(Semaphore::new(MAX_PENDING_UI_RESPONSES)),
            response_slot: None,
            kick: kick.clone(),
        };
        let writer_kick = kick.clone();
        let writing = tokio::spawn(async move {
            loop {
                let output = tokio::select! {
                    biased;
                    () = writer_kick.cancelled() => break,
                    output = queue.recv() => output,
                };
                let (line, gap, written, _response_slot) = match output {
                    Some(Output::Control(line, slot)) => (WireLine::Plain(line), None, None, slot),
                    Some(Output::Confirmed(line, written)) => {
                        (WireLine::Plain(line), None, Some(written), None)
                    }
                    Some(Output::Event {
                        line,
                        gap,
                        slot,
                        subscription,
                    }) => {
                        drop(slot);
                        if subscription.is_cancelled() {
                            continue;
                        }
                        (line, gap, None, None)
                    }
                    None => break,
                };
                let write = async {
                    if let Some(gap) = gap {
                        writer.write_all(gap.as_bytes()).await?;
                        writer.write_all(b"\n").await?;
                    }
                    for part in line.parts().into_iter().filter(|part| !part.is_empty()) {
                        writer.write_all(part.as_bytes()).await?;
                    }
                    writer.write_all(b"\n").await?;
                    if written.is_some() {
                        writer.flush().await?;
                    }
                    Ok::<(), std::io::Error>(())
                };
                tokio::select! {
                    () = writer_kick.cancelled() => break,
                    written = write => if written.is_err() { break },
                }
                if let Some(written) = written {
                    let _ = written.send(());
                }
            }
            writer_kick.cancel();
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
                () = self.shutdown_complete.cancelled() => {
                    let _ = client.send_confirmed(&json!({"type": protocol::SHUTDOWN})).await;
                    break;
                }
                event = lines.next_event() => event,
            };
            match event {
                JsonlEvent::Line(line) => self.handle_line(&client, &line).await,
                JsonlEvent::End(last) => {
                    if let Some(line) = last {
                        self.handle_line(&client, &line).await;
                    }
                    break;
                }
            }
        }
        kick.cancel();
        let sessions: Vec<Arc<Session>> = self.registry.lock().sessions.clone();
        for session in sessions {
            session.disconnect(client.id);
        }
        drop(client);
        let _ = writing.await;
    }
}
