use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use futures::future::{BoxFuture, FutureExt, Shared};
use parking_lot::Mutex;
use pixy_agent::{AgentListener, types::AgentMessage};
use pixy_ai::types::{AssistantContent, ImageContent, Message, StopReason};

use crate::{
    cli::args::Mode,
    core::{
        agent_session::{
            AgentSession, AgentSessionEvent, ExtensionBindings,
            NavigateTreeOptions as SessionNavigateTreeOptions, PromptOptions, ReloadOptions,
        },
        agent_session_runtime::{AgentSessionRuntime, RuntimeSwitchSessionOptions},
        extensions::{
            ExtensionCommandContextActions, ExtensionError, ExtensionMode, ForkOptions,
            NavigateTreeOptions, NewSessionOptions, SessionChange, SwitchSessionOptions,
        },
        output_guard::OutputGuard,
        session_manager::SessionStorage,
    },
    modes::{diagnostics_stderr::write_diagnostics_to_stderr, json_event::stringify_json_event},
    utils::json::stringify_compact,
};

/// Options for print mode.
#[derive(Clone)]
pub struct PrintModeOptions {
    /// `Mode::Json` streams all events; any other mode prints the final response only.
    pub mode: Mode,
    /// Additional prompts to send after `initial_message`.
    pub messages: Vec<String>,
    /// First message to send (may contain @file content).
    pub initial_message: Option<String>,
    /// Images to attach to the initial message.
    pub initial_images: Option<Vec<ImageContent>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShutdownSignal {
    Sigterm,
    Sighup,
}

impl ShutdownSignal {
    fn exit_code(self) -> i32 {
        match self {
            Self::Sigterm => 143,
            Self::Sighup => 129,
        }
    }
}

/// What print mode needs from the process: shutdown signals, exit, and cleanup of detached shell
/// children. The caller passes one in so print mode never touches the real process itself.
pub trait PrintModeProcess: Send + Sync {
    /// Calls `handler` each time `signal` arrives. The returned function stops listening.
    fn on_signal(
        &self,
        signal: ShutdownSignal,
        handler: Arc<dyn Fn() + Send + Sync>,
    ) -> Box<dyn FnOnce() + Send>;

    fn exit(&self, code: i32);

    fn kill_tracked_detached_children(&self);
}

pub struct PrintModeIo {
    pub output: OutputGuard,
    pub process: Arc<dyn PrintModeProcess>,
}

type Unsubscribe = Box<dyn Fn() + Send + Sync>;

struct PrintState {
    runtime: AgentSessionRuntime,
    json: bool,
    output: OutputGuard,
    process: Arc<dyn PrintModeProcess>,
    session: Mutex<AgentSession>,
    unsubscribe: Mutex<Option<Unsubscribe>>,
    unsubscribe_backpressure: Mutex<Option<Unsubscribe>>,
    disposing: Mutex<Option<Shared<BoxFuture<'static, ()>>>>,
    signal_count: AtomicUsize,
}

fn error_text(error: impl ToString) -> String {
    error.to_string()
}

impl PrintState {
    fn session(&self) -> AgentSession {
        self.session.lock().clone()
    }

    fn console_error(&self, message: &str) {
        let _ = self.output.write_stderr_line(message);
    }

    fn write_stdout(&self, text: &str) {
        if self.output.write_raw_stdout(text).is_err() {
            self.process.exit(1);
        }
    }

    fn write_json_event(&self, event: &AgentSessionEvent) {
        match stringify_json_event(event) {
            Ok(line) => self.write_stdout(&format!("{line}\n")),
            Err(error) => self.console_error(&error.to_string()),
        }
    }

    fn unsubscribe_all(&self) {
        if let Some(unsubscribe) = self.unsubscribe.lock().take() {
            unsubscribe();
        }
        if let Some(unsubscribe) = self.unsubscribe_backpressure.lock().take() {
            unsubscribe();
        }
    }

    /// Callers share one disposal, so a signal during the final disposal waits for it to finish.
    fn dispose_runtime(self: &Arc<Self>) -> Shared<BoxFuture<'static, ()>> {
        self.disposing
            .lock()
            .get_or_insert_with(|| {
                let state = self.clone();
                async move {
                    state.unsubscribe_all();
                    state.runtime.dispose().await;
                }
                .boxed()
                .shared()
            })
            .clone()
    }

    fn register_signal_handlers(self: &Arc<Self>) -> Vec<Box<dyn FnOnce() + Send>> {
        let handle = tokio::runtime::Handle::current();
        [ShutdownSignal::Sigterm, ShutdownSignal::Sighup]
            .into_iter()
            .map(|signal| {
                let state = self.clone();
                let handle = handle.clone();
                let exit_code = signal.exit_code();
                self.process.on_signal(
                    signal,
                    Arc::new(move || {
                        let count = state.signal_count.fetch_add(1, Ordering::SeqCst) + 1;
                        state.process.kill_tracked_detached_children();
                        if count > 1 {
                            state.process.exit(exit_code);
                        }
                        let state = state.clone();
                        handle.spawn(async move {
                            state.dispose_runtime().await;
                            state.process.exit(exit_code);
                        });
                    }),
                )
            })
            .collect()
    }

    fn command_context_actions(self: &Arc<Self>) -> ExtensionCommandContextActions {
        let closed = || "Session is closed".to_owned();

        let state = Arc::downgrade(self);
        let wait_for_idle = Arc::new(move |(): ()| {
            let session = state.upgrade().map(|state| state.session());
            Box::pin(async move {
                if let Some(session) = session {
                    session.wait_for_idle().await;
                }
            }) as BoxFuture<'static, ()>
        });

        let state = Arc::downgrade(self);
        let new_session = Arc::new(move |options: Option<NewSessionOptions>| {
            let runtime = state.upgrade().map(|state| state.runtime.clone());
            Box::pin(async move {
                let runtime = runtime.ok_or_else(closed)?;
                runtime.new_session(options).await.map_err(error_text)
            }) as BoxFuture<'static, Result<SessionChange, String>>
        });

        let state = Arc::downgrade(self);
        let fork = Arc::new(move |(entry_id, options): (String, Option<ForkOptions>)| {
            let runtime = state.upgrade().map(|state| state.runtime.clone());
            Box::pin(async move {
                let runtime = runtime.ok_or_else(closed)?;
                runtime
                    .fork(&entry_id, options)
                    .await
                    .map(|result| SessionChange {
                        cancelled: result.cancelled,
                    })
                    .map_err(error_text)
            }) as BoxFuture<'static, Result<SessionChange, String>>
        });

        let state = Arc::downgrade(self);
        let navigate_tree = Arc::new(
            move |(target_id, options): (String, Option<NavigateTreeOptions>)| {
                let session = state.upgrade().map(|state| state.session());
                Box::pin(async move {
                    let session = session.ok_or_else(closed)?;
                    let options = options.unwrap_or_default();
                    session
                        .navigate_tree(
                            &target_id,
                            SessionNavigateTreeOptions {
                                summarize: options.summarize.unwrap_or(false),
                                custom_instructions: options.custom_instructions,
                                replace_instructions: options.replace_instructions,
                                label: options.label,
                            },
                        )
                        .await
                        .map(|result| SessionChange {
                            cancelled: result.cancelled,
                        })
                }) as BoxFuture<'static, Result<SessionChange, String>>
            },
        );

        let state = Arc::downgrade(self);
        let switch_session = Arc::new(
            move |(session_path, options): (std::path::PathBuf, Option<SwitchSessionOptions>)| {
                let runtime = state.upgrade().map(|state| state.runtime.clone());
                Box::pin(async move {
                    let runtime = runtime.ok_or_else(closed)?;
                    runtime
                        .switch_session(
                            &session_path,
                            RuntimeSwitchSessionOptions {
                                with_session: options.and_then(|options| options.with_session),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(error_text)
                }) as BoxFuture<'static, Result<SessionChange, String>>
            },
        );

        let state = Arc::downgrade(self);
        let reload = Arc::new(move |(): ()| {
            let session = state.upgrade().map(|state| state.session());
            Box::pin(async move {
                let session = session.ok_or_else(closed)?;
                session.reload(ReloadOptions::default()).await
            }) as BoxFuture<'static, Result<(), String>>
        });

        ExtensionCommandContextActions {
            wait_for_idle: Some(wait_for_idle),
            new_session: Some(new_session),
            fork: Some(fork),
            navigate_tree: Some(navigate_tree),
            switch_session: Some(switch_session),
            reload: Some(reload),
        }
    }

    async fn rebind_session(self: &Arc<Self>) {
        let session = self.runtime.session();
        *self.session.lock() = session.clone();
        self.unsubscribe_all();
        let state = self.clone();
        let unsubscribe = session.subscribe(move |event| {
            if state.json {
                state.write_json_event(event);
            }
        });
        *self.unsubscribe.lock() = Some(unsubscribe);
        if self.json {
            let output = self.output.clone();
            let listener: AgentListener = Arc::new(move |_| {
                let output = output.clone();
                Box::pin(async move {
                    let _ = output.wait_for_raw_stdout_backpressure().await;
                    Ok(())
                })
            });
            *self.unsubscribe_backpressure.lock() =
                Some(Box::new(session.agent().subscribe(listener)));
        }
        let output = self.output.clone();
        session
            .bind_extensions(ExtensionBindings {
                mode: Some(if self.json {
                    ExtensionMode::Json
                } else {
                    ExtensionMode::Print
                }),
                command_context_actions: Some(self.command_context_actions()),
                on_error: Some(Arc::new(move |error: &ExtensionError| {
                    let _ = output.write_stderr_line(&format!(
                        "Extension error ({}): {}",
                        error.extension_path.display(),
                        error.error
                    ));
                })),
                ..Default::default()
            })
            .await;
    }

    async fn execute(self: &Arc<Self>, options: PrintModeOptions) -> Result<i32, String> {
        if self.json {
            let header = self
                .session()
                .session_manager()
                .lock()
                .get_header()
                .cloned();
            if let Some(header) = header {
                let line = stringify_compact(&header).map_err(error_text)?;
                self.write_stdout(&format!("{line}\n"));
            }
        }

        self.rebind_session().await;

        if let Some(initial_message) = options.initial_message.filter(|text| !text.is_empty()) {
            self.session()
                .prompt(
                    &initial_message,
                    PromptOptions {
                        images: options.initial_images,
                        ..Default::default()
                    },
                )
                .await?;
        }

        for message in &options.messages {
            self.session()
                .prompt(message, PromptOptions::default())
                .await?;
        }

        let mut exit_code = 0;
        if !self.json {
            let messages = self.session().state().messages;
            if let Some(AgentMessage::Llm(Message::Assistant(assistant))) = messages.last() {
                match assistant.stop_reason {
                    StopReason::Error | StopReason::Aborted => {
                        let fallback = if assistant.stop_reason == StopReason::Error {
                            "Request error"
                        } else {
                            "Request aborted"
                        };
                        let message = assistant
                            .error_message
                            .as_deref()
                            .filter(|message| !message.is_empty())
                            .unwrap_or(fallback);
                        self.console_error(message);
                        exit_code = 1;
                    }
                    stop_reason => {
                        for content in &assistant.content {
                            if let AssistantContent::Text(text) = content {
                                self.write_stdout(&format!("{}\n", text.text));
                            }
                        }
                        if stop_reason == StopReason::Length {
                            self.console_error(
                                "Response was truncated: the model reached its output token limit.",
                            );
                            exit_code = 1;
                        }
                    }
                }
            }
        }
        Ok(exit_code)
    }
}

/// Run in print (single-shot) mode.
/// Sends prompts to the agent and outputs the result.
pub async fn run_print_mode(
    runtime_host: &AgentSessionRuntime,
    io: PrintModeIo,
    options: PrintModeOptions,
) -> i32 {
    let state = Arc::new(PrintState {
        runtime: runtime_host.clone(),
        json: options.mode == Mode::Json,
        output: io.output,
        process: io.process,
        session: Mutex::new(runtime_host.session()),
        unsubscribe: Mutex::new(None),
        unsubscribe_backpressure: Mutex::new(None),
        disposing: Mutex::new(None),
        signal_count: AtomicUsize::new(0),
    });
    let signal_cleanups = state.register_signal_handlers();

    let rebind_state = state.clone();
    runtime_host.set_rebind_session(Some(Arc::new(move |_session| {
        let state = rebind_state.clone();
        Box::pin(async move {
            state.rebind_session().await;
            let diagnostics = state.runtime.take_unreported_diagnostics();
            let _ = write_diagnostics_to_stderr(&state.output, &diagnostics);
        })
    })));

    let exit_code = match state.execute(options).await {
        Ok(exit_code) => exit_code,
        Err(message) => {
            state.console_error(&message);
            1
        }
    };

    state.dispose_runtime().await;
    for cleanup in signal_cleanups {
        cleanup();
    }
    runtime_host.set_rebind_session(None);
    if state.output.flush_raw_stdout().await.is_err() && exit_code == 0 {
        return 1;
    }
    exit_code
}
