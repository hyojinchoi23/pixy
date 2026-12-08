use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use futures::future::BoxFuture;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use crate::utils::paths::{paths_equal, resolve_path};

use super::{
    agent_session::{AgentSession, NavigateTreeOptions, NavigateTreeResult},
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
        NewSessionOptions as StorageNewSessionOptions, SessionError, SessionSource, SharedSession,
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
    pub session_manager: SharedSession,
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
    #[error("Conversation changed or a conversation change is in progress")]
    StaleConversation { current: ConversationKey },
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

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationKey {
    pub conversation_id: String,
    pub generation: u64,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationChangeReason {
    SwitchSession,
    NewSession,
    Fork,
    Clone,
    NavigateTree,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationChanged {
    pub previous: ConversationKey,
    pub current: ConversationKey,
    pub session_file: Option<PathBuf>,
    pub reason: ConversationChangeReason,
}

pub type ConversationChangedListener =
    Arc<dyn Fn(&ConversationChanged, &AgentSession, &CancellationToken) + Send + Sync>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConversationWork {
    Mutation,
    ExtensionCommand,
}

pub(crate) struct AcceptedConversation {
    pub session: AgentSession,
    pub key: ConversationKey,
    runtime: AgentSessionRuntime,
    work: ConversationWork,
}

impl Drop for AcceptedConversation {
    fn drop(&mut self) {
        let mut state = self.runtime.inner.state.lock();
        if state.key != self.key {
            return;
        }
        match self.work {
            ConversationWork::Mutation => state.mutations -= 1,
            ConversationWork::ExtensionCommand => state.extension_commands -= 1,
        }
    }
}

pub(crate) struct ConversationTransition<'a> {
    runtime: &'a AgentSessionRuntime,
    reason: ConversationChangeReason,
    pub key: ConversationKey,
    pub current: ConversationKey,
    pub session: AgentSession,
    reserved: bool,
}

impl ConversationTransition<'_> {
    fn release(&mut self) {
        if std::mem::take(&mut self.reserved) {
            self.runtime.inner.state.lock().transition_owner = None;
        }
    }

    fn confirm(&mut self, replacement: Option<CreateAgentSessionRuntimeResult>) {
        let (change, session, cancel, listener) = {
            let mut state = self.runtime.inner.state.lock();
            let generation = state.key.generation + 1;
            if let Some(result) = replacement {
                state
                    .session
                    .transfer_shell_tasks_to(&result.session, generation);
                state.session = result.session;
                state.services = result.services;
                state.diagnostics = result.diagnostics;
                state.model_fallback_message = result.model_fallback_message;
            } else {
                state.session.update_shell_task_generation(generation);
            }
            state.cancel.cancel();
            state.cancel = CancellationToken::new();
            state.key = ConversationKey {
                conversation_id: state.session.session_id(),
                generation,
            };
            state.available = true;
            state.mutations = 0;
            state.extension_commands = 0;
            self.current = state.key.clone();
            (
                ConversationChanged {
                    previous: self.key.clone(),
                    current: self.current.clone(),
                    session_file: state.session.session_file(),
                    reason: self.reason,
                },
                state.session.clone(),
                state.cancel.clone(),
                state.conversation_changed.clone(),
            )
        };
        if let Some(listener) = listener {
            listener(&change, &session, &cancel);
        }
    }
}

impl Drop for ConversationTransition<'_> {
    fn drop(&mut self) {
        self.release();
    }
}

struct RuntimeState {
    key: ConversationKey,
    require_expected: bool,
    available: bool,
    transition_owner: Option<u64>,
    mutations: usize,
    extension_commands: usize,
    cancel: CancellationToken,
    conversation_changed: Option<ConversationChangedListener>,
    rebind_session: Option<RebindSession>,
    before_session_invalidate: Option<BeforeSessionInvalidate>,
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
        let key = ConversationKey {
            conversation_id: session.session_id(),
            generation: session.shell_task_generation(),
        };
        Self {
            inner: Arc::new(RuntimeInner {
                environment,
                create_runtime,
                state: Mutex::new(RuntimeState {
                    key,
                    require_expected: false,
                    available: true,
                    transition_owner: None,
                    mutations: 0,
                    extension_commands: 0,
                    cancel: CancellationToken::new(),
                    conversation_changed: None,
                    rebind_session: None,
                    before_session_invalidate: None,
                    session,
                    services,
                    diagnostics,
                    model_fallback_message,
                    reported_diagnostic_keys: Vec::new(),
                }),
            }),
        }
    }

    pub fn set_require_expected_conversation(&self, required: bool) {
        self.inner.state.lock().require_expected = required;
    }

    pub fn requires_expected_conversation(&self) -> bool {
        self.inner.state.lock().require_expected
    }

    pub fn conversation_key(&self) -> ConversationKey {
        self.inner.state.lock().key.clone()
    }

    pub fn set_conversation_changed_listener(&self, listener: Option<ConversationChangedListener>) {
        self.inner.state.lock().conversation_changed = listener;
    }

    pub(crate) fn conversation(&self) -> (AgentSession, ConversationKey, CancellationToken) {
        let state = self.inner.state.lock();
        (
            state.session.clone(),
            state.key.clone(),
            state.cancel.clone(),
        )
    }

    fn check_conversation(
        state: &RuntimeState,
        expected: Option<&ConversationKey>,
        required: bool,
        allow_reserved_transition: bool,
    ) -> RuntimeResult<()> {
        if !state.available
            || state.transition_owner.is_some_and(|generation| {
                !allow_reserved_transition || generation != state.key.generation
            })
            || expected.map_or(required && state.require_expected, |key| key != &state.key)
        {
            return Err(AgentSessionRuntimeError::StaleConversation {
                current: state.key.clone(),
            });
        }
        Ok(())
    }

    pub(crate) fn accept_command(
        &self,
        expected: Option<&ConversationKey>,
        prompt: Option<&str>,
    ) -> RuntimeResult<AcceptedConversation> {
        let mut state = self.inner.state.lock();
        Self::check_conversation(&state, expected, true, false)?;
        let work = if prompt.is_some_and(|text| state.session.is_extension_command(text)) {
            ConversationWork::ExtensionCommand
        } else {
            ConversationWork::Mutation
        };
        match work {
            ConversationWork::Mutation => state.mutations += 1,
            ConversationWork::ExtensionCommand => state.extension_commands += 1,
        }
        Ok(AcceptedConversation {
            session: state.session.clone(),
            key: state.key.clone(),
            runtime: self.clone(),
            work,
        })
    }

    pub(crate) fn accept_ui_response(
        &self,
        expected: Option<&ConversationKey>,
        respond: impl FnOnce(&ConversationKey),
    ) -> RuntimeResult<ConversationKey> {
        let state = self.inner.state.lock();
        if expected.is_some() || state.require_expected {
            Self::check_conversation(&state, expected, true, true)?;
        }
        respond(&state.key);
        Ok(state.key.clone())
    }

    pub(crate) fn begin_transition(
        &self,
        expected: Option<&ConversationKey>,
        reason: ConversationChangeReason,
        rpc: bool,
    ) -> RuntimeResult<ConversationTransition<'_>> {
        let mut state = self.inner.state.lock();
        Self::check_conversation(&state, expected, rpc, false)?;
        state.transition_owner = Some(state.key.generation);
        Ok(ConversationTransition {
            runtime: self,
            reason,
            key: state.key.clone(),
            current: state.key.clone(),
            session: state.session.clone(),
            reserved: true,
        })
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
        {
            let mut state = self.inner.state.lock();
            state.available = false;
            if state.require_expected {
                state.cancel.cancel();
            }
        }
        session.retire();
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
        session.dispose_for_replacement();
    }

    async fn create_runtime(
        &self,
        cwd: PathBuf,
        session_manager: SharedSession,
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

    async fn finish_session_replacement(
        &self,
        transition: &mut ConversationTransition<'_>,
        with_session: Option<WithSession>,
    ) -> RuntimeResult<()> {
        let rebind = self.inner.state.lock().rebind_session.clone();
        let session = self.session();
        let binding = rebind.map(|rebind| rebind(session.clone()));
        transition.release();
        if let Some(binding) = binding {
            binding.await;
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
        let mut transition =
            self.begin_transition(None, ConversationChangeReason::SwitchSession, false)?;
        self.switch_session_accepted(&mut transition, session_path, options)
            .await
    }

    pub(crate) async fn switch_session_accepted(
        &self,
        transition: &mut ConversationTransition<'_>,
        session_path: &Path,
        options: RuntimeSwitchSessionOptions,
    ) -> RuntimeResult<SessionChange> {
        if self
            .emit_before_switch(SessionSwitchReason::Resume, Some(session_path.to_owned()))
            .await
        {
            return Ok(SessionChange { cancelled: true });
        }

        let session = transition.session.clone();
        let previous_session_file = session.session_file();
        let custom_session_dir = session
            .session_manager()
            .lock()
            .get_custom_session_dir()
            .map(Path::to_owned);
        let session_manager = self.inner.environment.session_storage().open_session(
            &self.inner.environment,
            SessionSource::Open {
                path: session_path,
                directory: custom_session_dir.as_deref(),
                cwd_override: options.cwd_override.as_deref(),
            },
        )?;
        assert_session_cwd_exists(&*session_manager, &self.environment_in(&self.cwd()))?;
        let target_session_file = session_manager.get_session_file().map(Path::to_owned);
        let session_cwd = session_manager.get_cwd().to_owned();
        let same_file = previous_session_file
            .as_deref()
            .zip(target_session_file.as_deref())
            .is_some_and(|(previous, target)| {
                paths_equal(previous, target, &self.inner.environment)
            });
        if same_file
            && session_cwd == self.cwd()
            && options.with_session.is_none()
            && options.project_trust_context_factory.is_none()
        {
            let manager = session.session_manager().lock();
            if manager.get_session_id() == session_manager.get_session_id()
                && manager.get_leaf_id() == session_manager.get_leaf_id()
            {
                return Ok(SessionChange { cancelled: false });
            }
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
        transition.confirm(Some(created));
        self.finish_session_replacement(transition, options.with_session)
            .await?;
        Ok(SessionChange { cancelled: false })
    }

    pub async fn new_session(
        &self,
        options: Option<NewSessionOptions>,
    ) -> RuntimeResult<SessionChange> {
        let mut transition =
            self.begin_transition(None, ConversationChangeReason::NewSession, false)?;
        self.new_session_accepted(&mut transition, options).await
    }

    pub(crate) async fn new_session_accepted(
        &self,
        transition: &mut ConversationTransition<'_>,
        options: Option<NewSessionOptions>,
    ) -> RuntimeResult<SessionChange> {
        if self
            .emit_before_switch(SessionSwitchReason::New, None)
            .await
        {
            return Ok(SessionChange { cancelled: true });
        }

        let options = options.unwrap_or_default();
        let session = transition.session.clone();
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
            environment.session_storage().open_session(
                &environment,
                SessionSource::Create {
                    directory: session_dir.as_deref(),
                    options: StorageNewSessionOptions::default(),
                },
            )?
        } else {
            environment.session_storage().open_session(
                &environment,
                SessionSource::Memory {
                    options: StorageNewSessionOptions::default(),
                    entries: Vec::new(),
                },
            )?
        };
        if let Some(parent_session) = options.parent_session {
            session_manager.new_session(StorageNewSessionOptions {
                id: None,
                parent_session: Some(parent_session),
            })?;
        }

        let target_session_file = session_manager.get_session_file().map(Path::to_owned);
        let created = self
            .create_runtime(
                cwd,
                Arc::new(Mutex::new(session_manager)),
                SessionStartEvent {
                    reason: SessionStartReason::New,
                    previous_session_file,
                },
                None,
            )
            .await?;
        let setup_result = if let Some(setup) = options.setup {
            let result = setup(created.session.session_manager().clone()).await;
            created.session.refresh_context();
            result
        } else {
            Ok(())
        };
        self.teardown_current(SessionShutdownReason::New, target_session_file)
            .await;
        transition.confirm(Some(created));
        if let Err(error) = setup_result {
            self.finish_session_replacement(transition, None).await?;
            return Err(AgentSessionRuntimeError::Extension(error));
        }
        self.finish_session_replacement(transition, options.with_session)
            .await?;
        Ok(SessionChange { cancelled: false })
    }

    async fn replace_for_fork(
        &self,
        transition: &mut ConversationTransition<'_>,
        cwd: PathBuf,
        session_manager: SharedSession,
        previous_session_file: Option<PathBuf>,
    ) -> RuntimeResult<()> {
        let target_session_file = session_manager
            .lock()
            .get_session_file()
            .map(Path::to_owned);
        let created = self
            .create_runtime(
                cwd,
                session_manager,
                SessionStartEvent {
                    reason: SessionStartReason::Fork,
                    previous_session_file,
                },
                None,
            )
            .await?;
        self.teardown_current(SessionShutdownReason::Fork, target_session_file)
            .await;
        transition.confirm(Some(created));
        Ok(())
    }

    pub async fn fork(
        &self,
        entry_id: &str,
        options: Option<ForkOptions>,
    ) -> RuntimeResult<ForkResult> {
        let mut transition = self.begin_transition(None, ConversationChangeReason::Fork, false)?;
        self.fork_accepted(&mut transition, entry_id, options).await
    }

    pub(crate) async fn fork_accepted(
        &self,
        transition: &mut ConversationTransition<'_>,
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

        let session = transition.session.clone();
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
                let fork_environment = self.environment_in(&cwd);
                let mut session_manager = fork_environment.session_storage().open_session(
                    &fork_environment,
                    SessionSource::Create {
                        directory: session_dir.as_deref(),
                        options: StorageNewSessionOptions::default(),
                    },
                )?;
                session_manager.new_session(StorageNewSessionOptions {
                    id: None,
                    parent_session: Some(current_session_file),
                })?;
                self.replace_for_fork(
                    transition,
                    cwd,
                    Arc::new(Mutex::new(session_manager)),
                    previous_session_file,
                )
                .await?;
                self.finish_session_replacement(transition, options.with_session)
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
            let mut session_manager = self.inner.environment.session_storage().open_session(
                &self.inner.environment,
                SessionSource::Open {
                    path: &current_session_file,
                    directory: session_dir.as_deref(),
                    cwd_override: Some(&cwd),
                },
            )?;
            if session_manager
                .create_branched_session(&target_leaf_id)?
                .is_none()
            {
                return Err(AgentSessionRuntimeError::Invalid(
                    "Failed to create forked session",
                ));
            }
            let session_cwd = session_manager.get_cwd().to_owned();
            self.replace_for_fork(
                transition,
                session_cwd,
                Arc::new(Mutex::new(session_manager)),
                previous_session_file,
            )
            .await?;
            self.finish_session_replacement(transition, options.with_session)
                .await?;
            return Ok(ForkResult {
                cancelled: false,
                selected_text,
            });
        }

        let entries = {
            let manager = session.session_manager().lock();
            manager
                .get_header()
                .into_iter()
                .cloned()
                .chain(manager.get_entries())
                .collect()
        };
        let environment = self.environment_in(&cwd);
        let mut session_manager = environment.session_storage().open_session(
            &environment,
            SessionSource::Memory {
                options: StorageNewSessionOptions::default(),
                entries,
            },
        )?;
        match &target_leaf_id {
            None => {
                session_manager.new_session(StorageNewSessionOptions {
                    id: None,
                    parent_session: previous_session_file.clone(),
                })?;
            }
            Some(target_leaf_id) => {
                session_manager.create_branched_session(target_leaf_id)?;
            }
        }
        self.replace_for_fork(
            transition,
            cwd,
            Arc::new(Mutex::new(session_manager)),
            previous_session_file,
        )
        .await?;
        self.finish_session_replacement(transition, options.with_session)
            .await?;
        Ok(ForkResult {
            cancelled: false,
            selected_text,
        })
    }

    pub(crate) async fn navigate_tree_accepted(
        &self,
        transition: &mut ConversationTransition<'_>,
        target_id: &str,
        options: NavigateTreeOptions,
        from_extension: bool,
    ) -> Result<NavigateTreeResult, String> {
        {
            let state = self.inner.state.lock();
            if state.mutations > 0 || state.extension_commands > usize::from(from_extension) {
                return Err(
                    "Wait for the current response to finish before navigating the session tree."
                        .to_owned(),
                );
            }
        }
        let session = transition.session.clone();
        session
            .navigate_tree_with_confirmation(
                target_id,
                options,
                Some(&mut || {
                    session.clear_queue();
                    transition.confirm(None);
                    transition.release();
                }),
            )
            .await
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
        let mut transition =
            self.begin_transition(None, ConversationChangeReason::SwitchSession, false)?;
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

        let session_manager = self.inner.environment.session_storage().open_session(
            &self.inner.environment,
            SessionSource::Open {
                path: &destination_path,
                directory: custom_session_dir.as_deref(),
                cwd_override,
            },
        )?;
        if let Err(error) =
            assert_session_cwd_exists(&*session_manager, &self.environment_in(&self.cwd()))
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
        transition.confirm(Some(created));
        self.finish_session_replacement(&mut transition, None)
            .await?;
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
        &**options.session_manager.lock(),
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
