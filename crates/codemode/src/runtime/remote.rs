//! Runs the VM in another isolate, reached over an exchange such as a Durable Object stub, while
//! tools keep running in the caller.
//!
//! The caller keeps the host role (`RemoteCodemodeSandbox`: tools, call records, deadline, abort)
//! and the remote side only runs the VM (`serve_codemode_remote`).
//!
//! Protocol, one `execute` call per execution:
//!
//! ```text
//! client                                     remote
//! remote.execute(request, exchange) ───────▶ starts the VM (budgeted)
//!                                  ◀─────── exchange([...outputs, call])   one call per tool call
//! runs the tool, replies with result ──────▶ VM continues
//!                                  ◀─────── exchange([...outputs, done])   terminal, reply ignored
//! execute() resolves ◀────────────────────── VM stopped
//! ```
//!
//! Output is buffered on the remote side and sent with the next call or the terminal message, so
//! a script that prints in a loop does not make one exchange per line. Each exchange carries at
//! most one call, so concurrent tool calls are concurrent exchanges.
//!
//! Termination: the client cannot interrupt a remote VM that is computing. When the client
//! finishes first (deadline, abort, `close()`), it answers every pending and later exchange with
//! `Stop`, and the remote stops the VM at that point. A script that computes without calling a
//! tool runs until its interrupt budget is used up. The remote reports that as a `failure`
//! message, which the client turns into the same `kind: "timeout"` error a budgeted VM produces.
//!
//! Failure: if the remote's `execute` fails or returns without a terminal message, the execution
//! fails with `kind: "sandbox"`.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::future::BoxFuture;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::runtime::Handle;
use tokio::sync::oneshot;

use crate::runtime::execution::{
    CodemodeSandboxBase, CodemodeUsageError, VmChannel, VmEvents, VmLauncher,
};
use crate::runtime::inline::{DEFAULT_INTERRUPT_BUDGET, inline_launcher};
use crate::runtime::protocol::{HostToWorkerMessage, VmStartData, WorkerToHostMessage};
use crate::types::{CodemodeError, CodemodeErrorKind, CodemodeSandboxBaseOptions};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodemodeRemoteRequest {
    pub data: VmStartData,
    /// Requested interrupt budget. The remote may lower it, see [`CodemodeServeOptions`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupt_budget: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CodemodeRemoteFailureTag {
    #[serde(rename = "failure")]
    Failure,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CodemodeRemoteFailure {
    #[serde(rename = "type")]
    pub kind: CodemodeRemoteFailureTag,
    pub error: CodemodeError,
}

/// What the remote sends to the client: VM messages, or a failure outside the VM bridge.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CodemodeRemoteMessage {
    Failure(CodemodeRemoteFailure),
    Worker(WorkerToHostMessage),
}

impl CodemodeRemoteMessage {
    pub fn failure(error: CodemodeError) -> Self {
        Self::Failure(CodemodeRemoteFailure {
            kind: CodemodeRemoteFailureTag::Failure,
            error,
        })
    }
}

/// The client's answer to an exchange: the result of the call the exchange carried, `Nothing` when
/// it carried no call, or `Stop` once the client no longer wants the execution.
#[derive(Clone, Debug, PartialEq)]
pub enum CodemodeRemoteReply {
    Result(HostToWorkerMessage),
    Stop,
    Nothing,
}

/// Sends messages to the client and waits for its reply. The synchronous part of the call runs
/// when it is made, so calls reach the client in the order the VM produced them.
pub type CodemodeRemoteExchange = Arc<
    dyn Fn(Vec<CodemodeRemoteMessage>) -> BoxFuture<'static, Result<CodemodeRemoteReply, String>>
        + Send
        + Sync,
>;

/// The remote end. Anything with this method works, for example an in-process object in tests.
pub trait CodemodeRemote: Send + Sync {
    fn execute(
        &self,
        request: CodemodeRemoteRequest,
        exchange: CodemodeRemoteExchange,
    ) -> BoxFuture<'static, Result<(), String>>;
}

pub type CodemodeRemoteFactory =
    Arc<dyn Fn() -> Result<Arc<dyn CodemodeRemote>, String> + Send + Sync>;

#[derive(Clone)]
pub struct RemoteCodemodeSandboxOptions {
    pub base: CodemodeSandboxBaseOptions,
    /// Returns the remote that runs one execution, called once per `execute()`.
    pub remote: CodemodeRemoteFactory,
    /// Interrupt budget requested from the remote. Default: the remote's default.
    pub interrupt_budget: Option<u64>,
}

/// Output buffered on the remote before it is flushed without waiting for a call.
const FLUSH_ITEMS: usize = 1_000;
const FLUSH_CHARS: usize = 1 << 20;

#[derive(Clone, Copy, Debug, Default)]
pub struct CodemodeServeOptions {
    /// Upper bound for a request's interrupt budget, and the budget when a request names none.
    pub max_interrupt_budget: Option<u64>,
    /// Upper bound for a request's VM memory, and the limit when a request names none.
    pub max_memory_limit_bytes: Option<usize>,
}

struct ServeState {
    channel: Option<Arc<dyn VmChannel>>,
    ended: bool,
    buffered: Vec<CodemodeRemoteMessage>,
    buffered_chars: usize,
    unsent: Vec<HostToWorkerMessage>,
    resolve: Option<oneshot::Sender<()>>,
}

struct Serve {
    state: Mutex<ServeState>,
    exchange: CodemodeRemoteExchange,
    handle: Handle,
}

impl Serve {
    fn take_buffer(state: &mut ServeState) -> Vec<CodemodeRemoteMessage> {
        state.buffered_chars = 0;
        std::mem::take(&mut state.buffered)
    }

    fn end(self: &Arc<Self>, terminal: Option<CodemodeRemoteMessage>) {
        let (batch, channel, resolve) = {
            let mut state = self.state.lock();
            if state.ended {
                return;
            }
            state.ended = true;
            (
                Self::take_buffer(&mut state),
                state.channel.clone(),
                state.resolve.take(),
            )
        };
        let delivery = terminal.map(|terminal| {
            let mut messages = batch;
            messages.push(terminal);
            (self.exchange)(messages)
        });
        self.handle.spawn(async move {
            if let Some(delivery) = delivery {
                let _ = delivery.await;
            }
            if let Some(channel) = channel {
                channel.stop().await;
            }
            if let Some(resolve) = resolve {
                let _ = resolve.send(());
            }
        });
    }

    fn reply(self: &Arc<Self>, reply: CodemodeRemoteReply) {
        let message = {
            let state = self.state.lock();
            if state.ended {
                return;
            }
            match reply {
                CodemodeRemoteReply::Nothing => return,
                CodemodeRemoteReply::Stop => None,
                CodemodeRemoteReply::Result(message) => Some(message),
            }
        };
        let Some(message) = message else {
            self.end(None);
            return;
        };
        let channel = {
            let mut state = self.state.lock();
            match state.channel.clone() {
                Some(channel) => channel,
                None => {
                    state.unsent.push(message);
                    return;
                }
            }
        };
        channel.post(message);
    }

    fn send(self: &Arc<Self>, messages: Vec<CodemodeRemoteMessage>) {
        let pending = (self.exchange)(messages);
        let target = self.clone();
        self.handle.spawn(async move {
            match pending.await {
                Ok(reply) => target.reply(reply),
                Err(_) => target.end(None),
            }
        });
    }

    fn on_message(self: &Arc<Self>, message: WorkerToHostMessage) {
        let batch = {
            let mut state = self.state.lock();
            if state.ended {
                return;
            }
            match &message {
                WorkerToHostMessage::Output { item } => {
                    state.buffered_chars += item.chars();
                    state
                        .buffered
                        .push(CodemodeRemoteMessage::Worker(message.clone()));
                    if state.buffered.len() >= FLUSH_ITEMS || state.buffered_chars >= FLUSH_CHARS {
                        Some(Self::take_buffer(&mut state))
                    } else {
                        None
                    }
                }
                WorkerToHostMessage::Started { .. } => {
                    state
                        .buffered
                        .push(CodemodeRemoteMessage::Worker(message.clone()));
                    None
                }
                WorkerToHostMessage::Call { .. } | WorkerToHostMessage::Idle { .. } => {
                    let mut batch = Self::take_buffer(&mut state);
                    batch.push(CodemodeRemoteMessage::Worker(message.clone()));
                    Some(batch)
                }
                _ => {
                    drop(state);
                    self.end(Some(CodemodeRemoteMessage::Worker(message)));
                    return;
                }
            }
        };
        if let Some(batch) = batch {
            self.send(batch);
        }
    }
}

struct ServeEvents {
    serve: Arc<Serve>,
}

impl crate::runtime::execution::VmEventSink for ServeEvents {
    fn message(&self, message: WorkerToHostMessage) {
        self.serve.on_message(message);
    }

    fn raw_message(&self, message: serde_json::Value) {
        if let Ok(message) = serde_json::from_value::<WorkerToHostMessage>(message) {
            self.serve.on_message(message);
        }
    }

    fn failure(&self, error: CodemodeError) {
        self.serve.end(Some(CodemodeRemoteMessage::failure(error)));
    }
}

/// Remote side of [`RemoteCodemodeSandbox`]: runs one execution's VM and forwards everything it
/// reports through `exchange`. Resolves once the VM has stopped and the terminal message has
/// been delivered, or the client asked to stop.
pub fn serve_codemode_remote(
    request: CodemodeRemoteRequest,
    exchange: CodemodeRemoteExchange,
    options: CodemodeServeOptions,
) -> BoxFuture<'static, ()> {
    let max_budget = options
        .max_interrupt_budget
        .unwrap_or(DEFAULT_INTERRUPT_BUDGET);
    let budget = request
        .interrupt_budget
        .unwrap_or(max_budget)
        .min(max_budget);
    let requested_memory = request.data.memory_limit_bytes;
    let memory_limit_bytes = match (requested_memory, options.max_memory_limit_bytes) {
        (None, maximum) => maximum,
        (requested, None) => requested,
        (Some(requested), Some(maximum)) => Some(requested.min(maximum)),
    };
    let mut data = request.data;
    data.memory_limit_bytes = memory_limit_bytes;

    Box::pin(async move {
        let (resolve, resolved) = oneshot::channel();
        let serve = Arc::new(Serve {
            state: Mutex::new(ServeState {
                channel: None,
                ended: false,
                buffered: Vec::new(),
                buffered_chars: 0,
                unsent: Vec::new(),
                resolve: Some(resolve),
            }),
            exchange,
            handle: Handle::current(),
        });
        let events: VmEvents = Arc::new(ServeEvents {
            serve: serve.clone(),
        });
        match inline_launcher(Some(budget)).launch(data, events).await {
            Ok(channel) => {
                let unsent = {
                    let mut state = serve.state.lock();
                    if state.ended {
                        None
                    } else {
                        state.channel = Some(channel.clone());
                        Some(std::mem::take(&mut state.unsent))
                    }
                };
                let Some(unsent) = unsent else {
                    channel.stop().await;
                    let _ = resolved.await;
                    return;
                };
                for message in unsent {
                    channel.post(message);
                }
            }
            Err(message) => serve.end(Some(CodemodeRemoteMessage::failure(CodemodeError::new(
                CodemodeErrorKind::Sandbox,
                message,
            )))),
        }
        let _ = resolved.await;
    })
}

struct ClientState {
    stopped: AtomicBool,
    settled: AtomicBool,
    waiting: Mutex<HashMap<u32, oneshot::Sender<CodemodeRemoteReply>>>,
}

struct RemoteChannel {
    state: Arc<ClientState>,
}

impl VmChannel for RemoteChannel {
    fn post(&self, message: HostToWorkerMessage) {
        let sender = self.state.waiting.lock().remove(&message.id());
        if let Some(sender) = sender {
            let _ = sender.send(CodemodeRemoteReply::Result(message));
        }
    }

    fn stop(&self) -> BoxFuture<'static, ()> {
        self.state.stopped.store(true, Ordering::SeqCst);
        let waiting: Vec<_> = self.state.waiting.lock().drain().collect();
        for (_, sender) in waiting {
            let _ = sender.send(CodemodeRemoteReply::Stop);
        }
        Box::pin(std::future::ready(()))
    }
}

pub struct RemoteLauncher {
    remote: CodemodeRemoteFactory,
    interrupt_budget: Option<u64>,
}

impl VmLauncher for RemoteLauncher {
    fn launch(
        &self,
        data: VmStartData,
        events: VmEvents,
    ) -> BoxFuture<'static, Result<Arc<dyn VmChannel>, String>> {
        let remote = self.remote.clone();
        let interrupt_budget = self.interrupt_budget;
        Box::pin(async move {
            let state = Arc::new(ClientState {
                stopped: AtomicBool::new(false),
                settled: AtomicBool::new(false),
                waiting: Mutex::new(HashMap::new()),
            });
            let exchange_state = state.clone();
            let exchange_events = events.clone();
            let exchange: CodemodeRemoteExchange = Arc::new(move |messages| {
                let (sender, receiver) = oneshot::channel();
                if exchange_state.stopped.load(Ordering::SeqCst) {
                    let _ = sender.send(CodemodeRemoteReply::Stop);
                } else {
                    let call = messages.iter().find_map(|message| match message {
                        CodemodeRemoteMessage::Worker(WorkerToHostMessage::Call { id, .. }) => {
                            Some(*id)
                        }
                        _ => None,
                    });
                    match call {
                        Some(id) => {
                            exchange_state.waiting.lock().insert(id, sender);
                        }
                        None => {
                            let _ = sender.send(CodemodeRemoteReply::Nothing);
                        }
                    }
                    for message in messages {
                        match message {
                            CodemodeRemoteMessage::Failure(failure) => {
                                exchange_state.settled.store(true, Ordering::SeqCst);
                                exchange_events.failure(failure.error);
                            }
                            CodemodeRemoteMessage::Worker(message) => {
                                let terminal = matches!(
                                    message,
                                    WorkerToHostMessage::Done { .. }
                                        | WorkerToHostMessage::Crash { .. }
                                );
                                exchange_events.message(message);
                                if terminal {
                                    exchange_state.settled.store(true, Ordering::SeqCst);
                                }
                            }
                        }
                    }
                }
                Box::pin(async move {
                    receiver
                        .await
                        .map_err(|_| "The exchange was dropped".to_owned())
                })
            });
            let target = remote()
                .map_err(|message| format!("Failed to reach the remote sandbox: {message}"))?;
            let request = CodemodeRemoteRequest {
                data,
                interrupt_budget,
            };
            let run_state = state.clone();
            tokio::spawn(async move {
                let outcome = target.execute(request, exchange).await;
                match outcome {
                    Ok(()) => {
                        if !run_state.settled.load(Ordering::SeqCst)
                            && !run_state.stopped.load(Ordering::SeqCst)
                        {
                            events.failure(CodemodeError::new(
                                CodemodeErrorKind::Sandbox,
                                "Remote sandbox returned before the script settled",
                            ));
                        }
                    }
                    Err(message) => {
                        if !run_state.stopped.load(Ordering::SeqCst) {
                            events.failure(CodemodeError::new(
                                CodemodeErrorKind::Sandbox,
                                format!("Remote sandbox failed: {message}"),
                            ));
                        }
                    }
                }
            });
            Ok(Arc::new(RemoteChannel { state }) as Arc<dyn VmChannel>)
        })
    }
}

/// Runs each execution's VM on a remote while tools run here. Same API and results as
/// `CodemodeSandbox`, so it can replace it. Differences: a script that computes without calling a
/// tool is limited by the remote's interrupt budget rather than `timeout_ms`, and after a deadline or
/// abort the remote VM keeps computing until it next calls a tool or uses up that budget.
#[derive(Clone)]
pub struct RemoteCodemodeSandbox {
    base: CodemodeSandboxBase,
}

impl RemoteCodemodeSandbox {
    pub fn new(options: RemoteCodemodeSandboxOptions) -> Result<Self, CodemodeUsageError> {
        let launcher = Arc::new(RemoteLauncher {
            remote: options.remote,
            interrupt_budget: options.interrupt_budget,
        });
        Ok(Self {
            base: CodemodeSandboxBase::new(options.base, launcher)?,
        })
    }
}

impl std::ops::Deref for RemoteCodemodeSandbox {
    type Target = CodemodeSandboxBase;

    fn deref(&self) -> &CodemodeSandboxBase {
        &self.base
    }
}
