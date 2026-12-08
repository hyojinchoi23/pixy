mod batch;
mod environment;
mod error;
mod launch;
mod sessions;
mod wire;

use std::{
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use pixy_serve_client::{Client, ClientError, ConnectionState, CreateOptions, StoredQuery};
use serde_json::{Map, Value};
use tokio::{sync::watch, task::JoinHandle, time::timeout};

pub use batch::{Batcher, BridgeBatch, BridgeItem, ConnectionKind, FLUSH_INTERVAL, FLUSH_SIZE};
pub use environment::Environment;
pub use error::{BridgeError, ErrorCode, ErrorKind};
pub use launch::EXECUTABLE;
pub use wire::{ConnectInfo, ConnectReply};

use sessions::AttachedSessions;

pub const QUIT_DEADLINE: Duration = Duration::from_secs(5);

struct Connection {
    client: Client,
    info: Arc<ConnectInfo>,
    pid: Option<u32>,
    watcher: JoinHandle<()>,
}

enum ConnectionSlot {
    Empty,
    Incompatible(BridgeError),
    Open(Connection),
}

pub struct Bridge {
    environment: Environment,
    sidecar: Option<PathBuf>,
    batcher: Batcher,
    connection: tokio::sync::Mutex<ConnectionSlot>,
    sessions: AttachedSessions,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Bridge {
    pub fn new(environment: Environment, sidecar: Option<PathBuf>) -> Self {
        Self {
            environment,
            sidecar,
            batcher: Batcher::default(),
            connection: tokio::sync::Mutex::new(ConnectionSlot::Empty),
            sessions: AttachedSessions::default(),
        }
    }

    pub async fn next_batch(&self, after: u64) -> Option<Arc<BridgeBatch>> {
        self.batcher.next_batch(after).await
    }

    pub fn report(&self, error: BridgeError) {
        eprintln!("pixy-desktop: {error}");
        self.batcher.failure(error);
    }

    pub async fn connect(&self) -> Result<ConnectReply, BridgeError> {
        self.connect_using(launch::connect_or_launch(
            &self.environment,
            self.sidecar.as_deref(),
        ))
        .await
    }

    async fn connect_using(
        &self,
        launch: impl Future<Output = Result<launch::Launched, BridgeError>>,
    ) -> Result<ConnectReply, BridgeError> {
        let mut slot = self.connection.lock().await;
        if let ConnectionSlot::Open(connection) = &*slot {
            if connection.client.state() != ConnectionState::Closed {
                return self.connect_reply(&connection.info);
            }
            connection.watcher.abort();
            self.sessions.forget(&self.batcher);
            *slot = ConnectionSlot::Empty;
        }
        let launched = match launch.await {
            Ok(launched) => launched,
            Err(error) => {
                if error.kind == ErrorKind::ProtocolMismatch {
                    *slot = ConnectionSlot::Incompatible(error.clone());
                }
                return Err(error);
            }
        };
        let info = Arc::new(launched.info);
        let watcher = watch_connection(
            launched.client.watch_state(),
            self.batcher.clone(),
            self.sessions.clone(),
            info.clone(),
        );
        *slot = ConnectionSlot::Open(Connection {
            client: launched.client,
            info: info.clone(),
            pid: launched.pid,
            watcher,
        });
        self.connect_reply(&info)
    }

    fn connect_reply(&self, info: &ConnectInfo) -> Result<ConnectReply, BridgeError> {
        let connection = self
            .batcher
            .connection_snapshot()
            .ok_or_else(disconnected)?;
        Ok(ConnectReply {
            info: info.clone(),
            connection,
        })
    }

    pub async fn launched_pid(&self) -> Option<u32> {
        match &*self.connection.lock().await {
            ConnectionSlot::Open(connection) => connection.pid,
            _ => None,
        }
    }

    async fn connected(&self) -> Option<Client> {
        match &*self.connection.lock().await {
            ConnectionSlot::Open(connection) => Some(connection.client.clone()),
            _ => None,
        }
    }

    async fn client(&self) -> Result<Client, BridgeError> {
        self.connected().await.ok_or_else(disconnected)
    }

    pub async fn list_sessions(&self) -> Result<Vec<Value>, BridgeError> {
        let mut response = self
            .client()
            .await?
            .request(Map::from_iter([("type".into(), "host.list".into())]))
            .await?;
        let Value::Array(sessions) = response["data"]["sessions"].take() else {
            return Err(BridgeError::new(
                ErrorKind::Protocol,
                "Invalid session list.",
            ));
        };
        for entry in &sessions {
            if !wire::valid_summary(entry) {
                return Err(BridgeError::new(
                    ErrorKind::Protocol,
                    "Invalid session list entry.",
                ));
            }
        }
        Ok(sessions)
    }

    pub fn set_open_sessions(&self, ids: Vec<String>) {
        self.batcher.set_open_sessions(ids);
    }

    pub async fn list_stored(
        &self,
        cwd: Option<String>,
        all: bool,
    ) -> Result<Vec<Value>, BridgeError> {
        let query = StoredQuery {
            cwd: cwd.map(PathBuf::from),
            all,
            include_text: false,
        };
        let stored = self.client().await?.list_stored(query).await?;
        Ok(stored.iter().map(wire::stored_session).collect())
    }

    pub async fn create_session(
        &self,
        cwd: String,
        args: Vec<String>,
    ) -> Result<Value, BridgeError> {
        let options = CreateOptions::new(cwd).args(args);
        let client = self.client().await?;
        let (session, events) = client.create(options).await?;
        Ok(self.sessions.follow(session, events, &self.batcher))
    }

    pub async fn attach_session(
        &self,
        session: &str,
        since: u64,
        expected_conversation_id: Option<&str>,
    ) -> Result<Value, BridgeError> {
        let operation = self.sessions.operation(session);
        let _attaching = operation.acquire().await;
        let client = self.client().await?;
        self.sessions.release(session, &self.batcher).await?;
        let (session, events) = client
            .attach(session, Some(since), expected_conversation_id)
            .await?;
        Ok(self.sessions.follow(session, events, &self.batcher))
    }

    pub async fn detach_session(&self, session: &str) -> Result<(), BridgeError> {
        let operation = self.sessions.operation(session);
        let _detaching = operation.acquire().await;
        self.sessions.detach(session, &self.batcher).await
    }

    pub async fn close_session(&self, session: &str) -> Result<(), BridgeError> {
        close(&self.client().await?, session).await
    }

    pub async fn session_request(
        &self,
        session: &str,
        kind: &str,
        fields: Map<String, Value>,
    ) -> Result<Value, BridgeError> {
        let command = sessions::request_fields(kind, fields)?;
        let client = self.client().await?;
        let attached = self.sessions.session(session)?;
        let Some((expected, fields)) = command else {
            let response = client
                .request(Map::from_iter([
                    ("type".into(), "get_messages".into()),
                    ("session".into(), attached.id().into()),
                ]))
                .await?;
            return wire::snapshot_response(response);
        };
        let mut response = attached.request(kind, &expected, fields).await?;
        Ok(wire::command_response(
            response["key"].take(),
            response["data"].take(),
        ))
    }

    pub async fn stop_sessions(&self, deadline: Duration) -> Result<(), BridgeError> {
        let shutdown = self.shutdown_host(launch::serve_is_gone(&self.environment));
        match timeout(deadline, shutdown).await {
            Ok(outcome) => outcome,
            Err(_) => Err(BridgeError::new(
                ErrorKind::Timeout,
                "Pixy serve did not stop the sessions in time, so Pixy stayed open.",
            )),
        }
    }

    async fn shutdown_host(
        &self,
        serve_is_gone: impl Future<Output = bool>,
    ) -> Result<(), BridgeError> {
        let client = {
            let mut slot = self.connection.lock().await;
            match &*slot {
                ConnectionSlot::Empty => return Ok(()),
                ConnectionSlot::Incompatible(error) => {
                    if serve_is_gone.await {
                        *slot = ConnectionSlot::Empty;
                        return Ok(());
                    }
                    return Err(error.clone());
                }
                ConnectionSlot::Open(connection) => connection.client.clone(),
            }
        };
        let mut state = client.watch_state();
        loop {
            let connected = state
                .wait_for(|state| !matches!(state, ConnectionState::Reconnecting { .. }))
                .await
                .is_ok_and(|state| *state == ConnectionState::Connected);
            if !connected {
                return Ok(());
            }
            match client.shutdown_host().await {
                Ok(()) => return Ok(()),
                Err(ClientError::Disconnected | ClientError::Closed) => {
                    if state.changed().await.is_err() {
                        return Ok(());
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
    }
}

async fn close(client: &Client, session: &str) -> Result<(), BridgeError> {
    let mut message = Map::new();
    message.insert("type".into(), "host.close".into());
    message.insert("session".into(), session.into());
    client.request(message).await?;
    Ok(())
}

fn disconnected() -> BridgeError {
    BridgeError::new(
        ErrorKind::Disconnected,
        "The app is not connected to pixy serve yet.",
    )
}

fn watch_connection(
    mut state: watch::Receiver<ConnectionState>,
    batcher: Batcher,
    sessions: AttachedSessions,
    info: Arc<ConnectInfo>,
) -> JoinHandle<()> {
    let initial = *state.borrow_and_update();
    if initial == ConnectionState::Closed {
        sessions.forget(&batcher);
    }
    batcher.start_connection(initial, info.clone());
    tokio::spawn(async move {
        if initial == ConnectionState::Closed {
            return;
        }
        while state.changed().await.is_ok() {
            let current = *state.borrow_and_update();
            if current == ConnectionState::Closed {
                sessions.forget(&batcher);
            }
            batcher.connection(current, Some(&info));
            if current == ConnectionState::Closed {
                break;
            }
        }
    })
}

#[cfg(test)]
pub(crate) mod tests;
