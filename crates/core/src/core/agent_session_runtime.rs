use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use futures::future::BoxFuture;
use parking_lot::Mutex;
use serde_json::Value;
use thiserror::Error;

use crate::utils::paths::{paths_equal, resolve_path};

use super::{
    agent_session::AgentSession,
    agent_session_services::{AgentSessionRuntimeDiagnostic, AgentSessionServices},
    extensions::{
        ForkOptions, ForkPosition, NewSessionOptions, ProjectTrustContext, ReplacedSessionContext,
        SessionBeforeForkEvent, SessionBeforeSwitchEvent, SessionChange, SessionShutdownEvent,
        SessionShutdownReason, SessionStartEvent, SessionStartReason, SessionSwitchReason,
        WithSession, runner::emit_session_shutdown_event,
    },
    session_cwd::{MissingSessionCwdError, assert_session_cwd_exists},
    session_environment::SessionEnvironment,
    session_manager::{
        NewSessionOptions as StorageNewSessionOptions, SessionError, SessionManager, SessionStorage,
    },
};

/// The cwd-bound values of the services a runtime was created from. The model runtime, the settings
/// and the resource loader are owned by the session that was built from them.
#[derive(Clone, Debug)]
pub struct AgentSessionRuntimeServices {
    pub cwd: PathBuf,
    pub agent_dir: PathBuf,
}

impl From<&AgentSessionServices> for AgentSessionRuntimeServices {
    fn from(services: &AgentSessionServices) -> Self {
        Self {
            cwd: services.cwd.clone(),
            agent_dir: services.agent_dir.clone(),
        }
    }
}

/// Result returned by runtime creation: the created session, its cwd-bound services, and all
/// diagnostics collected during setup.
pub struct CreateAgentSessionRuntimeResult {
    pub session: AgentSession,
    pub model_fallback_message: Option<String>,
    pub services: AgentSessionRuntimeServices,
    pub diagnostics: Vec<AgentSessionRuntimeDiagnostic>,
}

pub struct CreateAgentSessionRuntimeOptions {
    pub cwd: PathBuf,
    pub agent_dir: PathBuf,
    pub session_manager: Arc<Mutex<SessionManager>>,
    pub session_start_event: Option<SessionStartEvent>,
    pub project_trust_context: Option<ProjectTrustContext>,
}

pub type RuntimeFactoryError = Box<dyn std::error::Error + Send + Sync>;

/// Creates a full runtime for a target cwd and session manager. The factory recreates cwd-bound
/// services for the effective cwd, resolves session options against those services, and finally
/// creates the AgentSession.
pub type CreateAgentSessionRuntimeFactory = Arc<
    dyn Fn(
            CreateAgentSessionRuntimeOptions,
        )
            -> BoxFuture<'static, Result<CreateAgentSessionRuntimeResult, RuntimeFactoryError>>
        + Send
        + Sync,
>;

pub type RebindSession = Arc<dyn Fn(AgentSession) -> BoxFuture<'static, ()> + Send + Sync>;

pub type SwitchPreflight =
    Arc<dyn Fn(PathBuf) -> BoxFuture<'static, Result<(), RuntimeFactoryError>> + Send + Sync>;

pub type BeforeSessionInvalidate = Arc<dyn Fn() + Send + Sync>;

pub type ProjectTrustContextFactory = Arc<dyn Fn(&Path) -> ProjectTrustContext + Send + Sync>;

/// Thrown when /import references a JSONL file path that does not exist.
#[derive(Debug, Error)]
#[error("File not found: {}", .file_path.display())]
pub struct SessionImportFileNotFoundError {
    pub file_path: PathBuf,
}

#[derive(Debug, Error)]
pub enum AgentSessionRuntimeError {
    #[error(transparent)]
    ImportFileNotFound(#[from] SessionImportFileNotFoundError),
    #[error(transparent)]
    MissingSessionCwd(#[from] MissingSessionCwdError),
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("{0}")]
    Create(RuntimeFactoryError),
    #[error("{0}")]
    Extension(String),
    #[error("{0}")]
    Invalid(&'static str),
}

pub type RuntimeResult<T> = Result<T, AgentSessionRuntimeError>;

#[derive(Clone, Default)]
pub struct RuntimeSwitchSessionOptions {
    pub cwd_override: Option<PathBuf>,
    pub with_session: Option<WithSession>,
    pub project_trust_context_factory: Option<ProjectTrustContextFactory>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ForkResult {
    pub cancelled: bool,
    pub selected_text: Option<String>,
}

fn extract_user_message_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|part| part["type"] == "text")
            .filter_map(|part| part["text"].as_str())
            .collect(),
        _ => String::new(),
    }
}

struct RuntimeState {
    rebind_session: Option<RebindSession>,
    before_session_invalidate: Option<BeforeSessionInvalidate>,
    switch_preflight: Option<SwitchPreflight>,
    session: AgentSession,
    services: AgentSessionRuntimeServices,
    diagnostics: Vec<AgentSessionRuntimeDiagnostic>,
    model_fallback_message: Option<String>,
    reported_diagnostic_keys: Vec<String>,
}

struct RuntimeInner {
    environment: SessionEnvironment,
    create_runtime: CreateAgentSessionRuntimeFactory,
    state: Mutex<RuntimeState>,
}

/// Owns the current AgentSession plus its cwd-bound services.
///
/// Session replacement methods tear down the current runtime first, then create and apply the
/// next runtime. If creation fails, the error is propagated to the caller. The caller is
/// responsible for user-facing error handling. Clones share the same runtime.
#[derive(Clone)]
pub struct AgentSessionRuntime {
    inner: Arc<RuntimeInner>,
}

impl AgentSessionRuntime {
    pub fn new(
        environment: SessionEnvironment,
        session: AgentSession,
        services: AgentSessionRuntimeServices,
        create_runtime: CreateAgentSessionRuntimeFactory,
        diagnostics: Vec<AgentSessionRuntimeDiagnostic>,
        model_fallback_message: Option<String>,
    ) -> Self {
        Self {
            inner: Arc::new(RuntimeInner {
                environment,
                create_runtime,
                state: Mutex::new(RuntimeState {
                    rebind_session: None,
                    before_session_invalidate: None,
                    switch_preflight: None,
                    session,
                    services,
                    diagnostics,
                    model_fallback_message,
                    reported_diagnostic_keys: Vec::new(),
                }),
            }),
        }
    }

    pub fn services(&self) -> AgentSessionRuntimeServices {
        self.inner.state.lock().services.clone()
    }

    pub fn session(&self) -> AgentSession {
        self.inner.state.lock().session.clone()
    }

    pub fn cwd(&self) -> PathBuf {
        self.inner.state.lock().services.cwd.clone()
    }

    pub fn diagnostics(&self) -> Vec<AgentSessionRuntimeDiagnostic> {
        self.inner.state.lock().diagnostics.clone()
    }

    pub fn model_fallback_message(&self) -> Option<String> {
        self.inner.state.lock().model_fallback_message.clone()
    }

    /// Return the current runtime's diagnostics that were not reported yet, and mark them reported.
    ///
    /// The host calls this at startup and after each session replacement (/new, /resume, /fork,
    /// import), whose runtime collects its diagnostics again. A diagnostic with the same type and
    /// message as one returned before is left out, so an unchanged settings warning is not repeated
    /// on every replacement.
    pub fn take_unreported_diagnostics(&self) -> Vec<AgentSessionRuntimeDiagnostic> {
        let mut state = self.inner.state.lock();
        let diagnostics = state.diagnostics.clone();
        diagnostics
            .into_iter()
            .filter(|diagnostic| {
                let key = format!("{:?}\0{}", diagnostic.kind, diagnostic.message);
                if state.reported_diagnostic_keys.contains(&key) {
                    return false;
                }
                state.reported_diagnostic_keys.push(key);
                true
            })
            .collect()
    }

    pub fn set_rebind_session(&self, rebind_session: Option<RebindSession>) {
        self.inner.state.lock().rebind_session = rebind_session;
    }

    /// Sets a check that runs before the current session is torn down for `switch_session`. When
    /// it fails the switch fails and the current session stays untouched.
    pub fn set_switch_preflight(&self, preflight: Option<SwitchPreflight>) {
        self.inner.state.lock().switch_preflight = preflight;
    }

    /// Set a synchronous callback that runs after `session_shutdown` handlers finish but before
    /// the current session is invalidated.
    ///
    /// This is for host-owned UI teardown that must not yield to the event loop, such as
    /// detaching extension-provided TUI components before the old extension context becomes stale.
    pub fn set_before_session_invalidate(&self, callback: Option<BeforeSessionInvalidate>) {
        self.inner.state.lock().before_session_invalidate = callback;
    }

    fn environment_in(&self, cwd: &Path) -> SessionEnvironment {
        self.inner.environment.clone().with_cwd(cwd)
    }

    async fn emit_before_switch(
        &self,
        reason: SessionSwitchReason,
        target_session_file: Option<PathBuf>,
    ) -> bool {
        let session = self.session();
        let runner = session.extension_runner();
        if !runner.has_handlers::<SessionBeforeSwitchEvent>() {
            return false;
        }
        let result = runner
            .emit(SessionBeforeSwitchEvent {
                reason,
                target_session_file,
            })
            .await;
        result.is_some_and(|result| result.cancel == Some(true))
    }

    async fn emit_before_fork(&self, entry_id: &str, position: ForkPosition) -> bool {
        let session = self.session();
        let runner = session.extension_runner();
        if !runner.has_handlers::<SessionBeforeForkEvent>() {
            return false;
        }
        let result = runner
            .emit(SessionBeforeForkEvent {
                entry_id: entry_id.to_owned(),
                position,
            })
            .await;
        result.is_some_and(|result| result.cancel == Some(true))
    }

    fn invalidate_hook(&self) {
        let hook = self.inner.state.lock().before_session_invalidate.clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    async fn teardown_current(
        &self,
        reason: SessionShutdownReason,
        target_session_file: Option<PathBuf>,
    ) {
        let session = self.session();
        session.abort().await;
        emit_session_shutdown_event(
            &session.extension_runner(),
            SessionShutdownEvent {
                reason,
                target_session_file,
            },
        )
        .await;
        self.invalidate_hook();
        session.dispose();
    }

    async fn create_runtime(
        &self,
        cwd: PathBuf,
        session_manager: Arc<Mutex<SessionManager>>,
        session_start_event: SessionStartEvent,
        project_trust_context: Option<ProjectTrustContext>,
    ) -> RuntimeResult<CreateAgentSessionRuntimeResult> {
        let agent_dir = self.services().agent_dir;
        (self.inner.create_runtime)(CreateAgentSessionRuntimeOptions {
            cwd,
            agent_dir,
            session_manager,
            session_start_event: Some(session_start_event),
            project_trust_context,
        })
        .await
        .map_err(AgentSessionRuntimeError::Create)
    }

    fn apply_runtime(&self, result: CreateAgentSessionRuntimeResult) {
        let mut state = self.inner.state.lock();
        state.session = result.session;
        state.services = result.services;
        state.diagnostics = result.diagnostics;
        state.model_fallback_message = result.model_fallback_message;
    }

    async fn create_and_apply(
        &self,
        cwd: PathBuf,
        session_manager: Arc<Mutex<SessionManager>>,
        session_start_event: SessionStartEvent,
        project_trust_context: Option<ProjectTrustContext>,
    ) -> RuntimeResult<()> {
        let result = self
            .create_runtime(
                cwd,
                session_manager,
                session_start_event,
                project_trust_context,
            )
            .await?;
        self.apply_runtime(result);
        Ok(())
    }

    async fn finish_session_replacement(
        &self,
        with_session: Option<WithSession>,
    ) -> RuntimeResult<()> {
        let rebind = self.inner.state.lock().rebind_session.clone();
        let session = self.session();
        if let Some(rebind) = rebind {
            rebind(session.clone()).await;
        }
        if let Some(with_session) = with_session {
            let context: ReplacedSessionContext =
                session.extension_runner().create_command_context();
            with_session(context)
                .await
                .map_err(AgentSessionRuntimeError::Extension)?;
        }
        Ok(())
    }

    pub async fn switch_session(
        &self,
        session_path: &Path,
        options: RuntimeSwitchSessionOptions,
    ) -> RuntimeResult<SessionChange> {
        if self
            .emit_before_switch(SessionSwitchReason::Resume, Some(session_path.to_owned()))
            .await
        {
            return Ok(SessionChange { cancelled: true });
        }

        let session = self.session();
        let previous_session_file = session.session_file();
        let custom_session_dir = session
            .session_manager()
            .lock()
            .get_custom_session_dir()
            .map(Path::to_owned);
        let session_manager = SessionManager::open(
            &self.inner.environment,
            session_path,
            custom_session_dir.as_deref(),
            options.cwd_override.as_deref(),
        )?;
        assert_session_cwd_exists(&session_manager, &self.environment_in(&self.cwd()))?;
        let target_session_file = session_manager.get_session_file().map(Path::to_owned);
        let session_cwd = session_manager.get_cwd().to_owned();
        let preflight = self.inner.state.lock().switch_preflight.clone();
        if let Some(preflight) = preflight {
            preflight(session_cwd.clone())
                .await
                .map_err(AgentSessionRuntimeError::Create)?;
        }
        let project_trust_context = options
            .project_trust_context_factory
            .as_ref()
            .map(|factory| factory(&session_cwd));
        let created = self
            .create_runtime(
                session_cwd,
                Arc::new(Mutex::new(session_manager)),
                SessionStartEvent {
                    reason: SessionStartReason::Resume,
                    previous_session_file,
                },
                project_trust_context,
            )
            .await?;
        self.teardown_current(SessionShutdownReason::Resume, target_session_file)
            .await;
        self.apply_runtime(created);
        self.finish_session_replacement(options.with_session)
            .await?;
        Ok(SessionChange { cancelled: false })
    }

    pub async fn new_session(
        &self,
        options: Option<NewSessionOptions>,
    ) -> RuntimeResult<SessionChange> {
        if self
            .emit_before_switch(SessionSwitchReason::New, None)
            .await
        {
            return Ok(SessionChange { cancelled: true });
        }

        let options = options.unwrap_or_default();
        let session = self.session();
        let previous_session_file = session.session_file();
        let cwd = self.cwd();
        let environment = self.environment_in(&cwd);
        let (session_dir, persisted) = {
            let manager = session.session_manager().lock();
            (
                manager.get_custom_session_dir().map(Path::to_owned),
                manager.is_persisted(),
            )
        };
        let mut session_manager = if persisted {
            SessionManager::create(
                &environment,
                session_dir.as_deref(),
                StorageNewSessionOptions::default(),
            )?
        } else {
            SessionManager::in_memory(
                &environment,
                StorageNewSessionOptions::default(),
                Vec::new(),
            )?
        };
        if let Some(parent_session) = options.parent_session {
            session_manager.new_session(StorageNewSessionOptions {
                id: None,
                parent_session: Some(parent_session),
            })?;
        }

        let target_session_file = session_manager.get_session_file().map(Path::to_owned);
        self.teardown_current(SessionShutdownReason::New, target_session_file)
            .await;
        self.create_and_apply(
            cwd,
            Arc::new(Mutex::new(session_manager)),
            SessionStartEvent {
                reason: SessionStartReason::New,
                previous_session_file,
            },
            None,
        )
        .await?;
        if let Some(setup) = options.setup {
            let session = self.session();
            setup(session.session_manager().clone())
                .await
                .map_err(AgentSessionRuntimeError::Extension)?;
            session.refresh_context();
        }
        self.finish_session_replacement(options.with_session)
            .await?;
        Ok(SessionChange { cancelled: false })
    }

    async fn replace_for_fork(
        &self,
        cwd: PathBuf,
        session_manager: Arc<Mutex<SessionManager>>,
        previous_session_file: Option<PathBuf>,
    ) -> RuntimeResult<()> {
        self.create_and_apply(
            cwd,
            session_manager,
            SessionStartEvent {
                reason: SessionStartReason::Fork,
                previous_session_file,
            },
            None,
        )
        .await
    }

    pub async fn fork(
        &self,
        entry_id: &str,
        options: Option<ForkOptions>,
    ) -> RuntimeResult<ForkResult> {
        let options = options.unwrap_or_default();
        let position = options.position.unwrap_or(ForkPosition::Before);
        if self.emit_before_fork(entry_id, position).await {
            return Ok(ForkResult {
                cancelled: true,
                selected_text: None,
            });
        }

        let session = self.session();
        let selected_entry = session
            .session_manager()
            .lock()
            .get_entry(entry_id)
            .cloned()
            .ok_or(AgentSessionRuntimeError::Invalid(
                "Invalid entry ID for forking",
            ))?;
        let (target_leaf_id, selected_text) = match position {
            ForkPosition::At => (Some(entry_id.to_owned()), None),
            ForkPosition::Before => {
                if selected_entry["type"] != "message"
                    || selected_entry["message"]["role"] != "user"
                {
                    return Err(AgentSessionRuntimeError::Invalid(
                        "Invalid entry ID for forking",
                    ));
                }
                (
                    selected_entry["parentId"].as_str().map(str::to_owned),
                    Some(extract_user_message_text(
                        &selected_entry["message"]["content"],
                    )),
                )
            }
        };

        let previous_session_file = session.session_file();
        let cwd = self.cwd();
        let persisted = session.session_manager().lock().is_persisted();
        if persisted {
            let current_session_file =
                previous_session_file
                    .clone()
                    .ok_or(AgentSessionRuntimeError::Invalid(
                        "Persisted session is missing a session file",
                    ))?;
            let session_dir = session
                .session_manager()
                .lock()
                .get_custom_session_dir()
                .map(Path::to_owned);
            let Some(target_leaf_id) = target_leaf_id else {
                let mut session_manager = SessionManager::create(
                    &self.environment_in(&cwd),
                    session_dir.as_deref(),
                    StorageNewSessionOptions::default(),
                )?;
                session_manager.new_session(StorageNewSessionOptions {
                    id: None,
                    parent_session: Some(current_session_file),
                })?;
                let target_session_file = session_manager.get_session_file().map(Path::to_owned);
                self.teardown_current(SessionShutdownReason::Fork, target_session_file)
                    .await;
                self.replace_for_fork(
                    cwd,
                    Arc::new(Mutex::new(session_manager)),
                    previous_session_file,
                )
                .await?;
                self.finish_session_replacement(options.with_session)
                    .await?;
                return Ok(ForkResult {
                    cancelled: false,
                    selected_text,
                });
            };

            if !current_session_file.exists() {
                return Err(AgentSessionRuntimeError::Invalid(
                    "This session has not been saved yet. Send a message before cloning or forking it.",
                ));
            }
            let mut session_manager = SessionManager::open(
                &self.inner.environment,
                &current_session_file,
                session_dir.as_deref(),
                Some(&cwd),
            )?;
            if session_manager
                .create_branched_session(&target_leaf_id)?
                .is_none()
            {
                return Err(AgentSessionRuntimeError::Invalid(
                    "Failed to create forked session",
                ));
            }
            let target_session_file = session_manager.get_session_file().map(Path::to_owned);
            let session_cwd = session_manager.get_cwd().to_owned();
            self.teardown_current(SessionShutdownReason::Fork, target_session_file)
                .await;
            self.replace_for_fork(
                session_cwd,
                Arc::new(Mutex::new(session_manager)),
                previous_session_file,
            )
            .await?;
            self.finish_session_replacement(options.with_session)
                .await?;
            return Ok(ForkResult {
                cancelled: false,
                selected_text,
            });
        }

        let session_manager = session.session_manager().clone();
        let target_session_file = session_manager
            .lock()
            .get_session_file()
            .map(Path::to_owned);
        self.teardown_current(SessionShutdownReason::Fork, target_session_file)
            .await;
        match &target_leaf_id {
            None => {
                session_manager
                    .lock()
                    .new_session(StorageNewSessionOptions {
                        id: None,
                        parent_session: previous_session_file.clone(),
                    })?;
            }
            Some(target_leaf_id) => {
                session_manager
                    .lock()
                    .create_branched_session(target_leaf_id)?;
            }
        }
        self.replace_for_fork(cwd, session_manager, previous_session_file)
            .await?;
        self.finish_session_replacement(options.with_session)
            .await?;
        Ok(ForkResult {
            cancelled: false,
            selected_text,
        })
    }

    /// Import a session JSONL file and switch runtime state to the imported session.
    ///
    /// Returns `{ cancelled: true }` when cancelled by `session_before_switch`.
    /// Fails with `SessionImportFileNotFoundError` when the input path does not exist, and with
    /// `MissingSessionCwdError` when the imported session cwd cannot be resolved and no override
    /// is provided.
    pub async fn import_from_jsonl(
        &self,
        input_path: &Path,
        cwd_override: Option<&Path>,
    ) -> RuntimeResult<SessionChange> {
        let resolved_path = resolve_path(input_path, &self.inner.environment)?;
        if !resolved_path.exists() {
            return Err(SessionImportFileNotFoundError {
                file_path: resolved_path,
            }
            .into());
        }

        let session = self.session();
        let (session_dir, custom_session_dir) = {
            let manager = session.session_manager().lock();
            (
                manager.get_session_dir().to_owned(),
                manager.get_custom_session_dir().map(Path::to_owned),
            )
        };
        if !session_dir.exists() {
            fs::create_dir_all(&session_dir)?;
        }

        let file_name = resolved_path.file_name().unwrap_or_default();
        let mut destination_path = session_dir.join(file_name);
        let source_already_stored =
            paths_equal(&destination_path, &resolved_path, &self.inner.environment);
        if !source_already_stored {
            let name = destination_path
                .file_stem()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let extension = destination_path
                .extension()
                .map(|extension| format!(".{}", extension.to_string_lossy()))
                .unwrap_or_default();
            let mut suffix = 1;
            while destination_path.exists() {
                destination_path = session_dir.join(format!("{name}-{suffix}{extension}"));
                suffix += 1;
            }
        }
        if self
            .emit_before_switch(SessionSwitchReason::Resume, Some(destination_path.clone()))
            .await
        {
            return Ok(SessionChange { cancelled: true });
        }

        let previous_session_file = session.session_file();
        if !source_already_stored {
            let mut source = fs::File::open(&resolved_path)?;
            let mut destination = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&destination_path)?;
            io::copy(&mut source, &mut destination)?;
        }

        let session_manager = SessionManager::open(
            &self.inner.environment,
            &destination_path,
            custom_session_dir.as_deref(),
            cwd_override,
        )?;
        if let Err(error) =
            assert_session_cwd_exists(&session_manager, &self.environment_in(&self.cwd()))
        {
            if !source_already_stored {
                let _ = fs::remove_file(&destination_path);
            }
            return Err(error.into());
        }
        let target_session_file = session_manager.get_session_file().map(Path::to_owned);
        let session_cwd = session_manager.get_cwd().to_owned();
        let created = self
            .create_runtime(
                session_cwd,
                Arc::new(Mutex::new(session_manager)),
                SessionStartEvent {
                    reason: SessionStartReason::Resume,
                    previous_session_file,
                },
                None,
            )
            .await?;
        self.teardown_current(SessionShutdownReason::Resume, target_session_file)
            .await;
        self.apply_runtime(created);
        self.finish_session_replacement(None).await?;
        Ok(SessionChange { cancelled: false })
    }

    /// Dispose the session for process exit. Also waits for credential writes in progress: an
    /// OAuth refresh may already have spent the old single-use refresh token, so exiting before the
    /// new one is saved would lose the login (#11692).
    pub async fn dispose(&self) {
        let session = self.session();
        session.abort().await;
        emit_session_shutdown_event(
            &session.extension_runner(),
            SessionShutdownEvent {
                reason: SessionShutdownReason::Quit,
                target_session_file: None,
            },
        )
        .await;
        self.invalidate_hook();
        session.dispose();
        let model_runtime = session.model_runtime().clone();
        let handle = tokio::runtime::Handle::current();
        let _ = tokio::task::spawn_blocking(move || {
            let runtime = model_runtime.lock();
            handle.block_on(runtime.settle_credential_writes());
        })
        .await;
    }
}

/// Create the initial runtime from a runtime factory and initial session target.
///
/// The same factory is stored on the returned AgentSessionRuntime and reused for later /new,
/// /resume, /fork, and import flows.
pub async fn create_agent_session_runtime(
    environment: SessionEnvironment,
    create_runtime: CreateAgentSessionRuntimeFactory,
    options: CreateAgentSessionRuntimeOptions,
) -> RuntimeResult<AgentSessionRuntime> {
    assert_session_cwd_exists(
        &*options.session_manager.lock(),
        &environment.clone().with_cwd(&options.cwd),
    )?;
    let result = create_runtime(options)
        .await
        .map_err(AgentSessionRuntimeError::Create)?;
    Ok(AgentSessionRuntime::new(
        environment,
        result.session,
        result.services,
        create_runtime,
        result.diagnostics,
        result.model_fallback_message,
    ))
}
