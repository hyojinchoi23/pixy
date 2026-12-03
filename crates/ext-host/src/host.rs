use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use futures::{channel::oneshot, future::BoxFuture};
use serde_json::Value;

use crate::engine::{Command, run_vm};

pub type Spawner = Arc<dyn Fn(BoxFuture<'static, ()>) + Send + Sync>;

pub enum BridgeReply {
    Ready(Result<Value, String>),
    Pending(BoxFuture<'static, Result<Value, String>>),
}

pub type Bridge = Arc<dyn Fn(&str, u64, Value) -> BridgeReply + Send + Sync>;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub memory_bytes: usize,
    pub slice: Duration,
    pub stack_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            memory_bytes: 256 * 1024 * 1024,
            slice: Duration::from_secs(10),
            stack_bytes: 1024 * 1024,
        }
    }
}

pub struct HostOptions {
    pub limits: Limits,
    pub bootstrap: String,
    pub modules: Vec<(String, String)>,
    pub bridge: Bridge,
    pub spawn: Spawner,
    pub enter: Option<tokio::runtime::Handle>,
}

pub struct JsHost {
    commands: mpsc::Sender<Command>,
    next_invocation: AtomicU64,
}

impl JsHost {
    pub fn start(options: HostOptions) -> Result<Self, String> {
        let (commands, inbox) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let sender = commands.clone();
        thread::Builder::new()
            .name("pixy-ext-host".to_owned())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || run_vm(options, sender, inbox, ready_tx))
            .map_err(|error| format!("Cannot start the extension host thread: {error}"))?;
        ready_rx
            .recv()
            .map_err(|_| "The extension host stopped while starting".to_owned())??;
        Ok(Self {
            commands,
            next_invocation: AtomicU64::new(1),
        })
    }

    pub fn load(&self, entry: &Path) -> Result<(), String> {
        let (reply, receiver) = mpsc::channel();
        let invocation = self.next_invocation.fetch_add(1, Ordering::Relaxed);
        self.commands
            .send(Command::Load {
                invocation,
                entry: PathBuf::from(entry),
                reply,
            })
            .map_err(|_| STOPPED.to_owned())?;
        receiver
            .recv_timeout(Duration::from_secs(120))
            .map_err(|_| "The extension factory did not finish loading in time".to_owned())?
    }

    pub async fn invoke(&self, handler: u64, scope: u64, payload: &Value) -> Result<Value, String> {
        self.invoke_queued(handler, scope, payload)?.await
    }

    pub fn invoke_queued(
        &self,
        handler: u64,
        scope: u64,
        payload: &Value,
    ) -> Result<BoxFuture<'static, Result<Value, String>>, String> {
        let (reply, receiver) = oneshot::channel();
        let invocation = self.next_invocation.fetch_add(1, Ordering::Relaxed);
        self.commands
            .send(Command::Invoke {
                invocation,
                handler,
                scope,
                payload: payload.to_string(),
                reply,
            })
            .map_err(|_| STOPPED.to_owned())?;
        Ok(Box::pin(async move {
            let json = receiver.await.map_err(|_| STOPPED.to_owned())??;
            serde_json::from_str(&json).map_err(|error| format!("Invalid extension reply: {error}"))
        }))
    }
}

impl Drop for JsHost {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Shutdown);
    }
}

const STOPPED: &str = "The extension host is no longer running";
