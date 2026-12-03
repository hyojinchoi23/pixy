use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use parking_lot::Mutex;
use pixy_ai::providers::faux::{
    FauxModelDefinition, FauxProviderHandle, FauxResponseStep, RegisterFauxProviderOptions,
    faux_provider,
};
use pixy_core::{
    config::AppConfig,
    core::{
        agent_session_runtime::{
            AgentSessionRuntime, AgentSessionRuntimeServices, CreateAgentSessionRuntimeFactory,
            CreateAgentSessionRuntimeOptions, CreateAgentSessionRuntimeResult,
            create_agent_session_runtime,
        },
        agent_session_services::{
            AgentSessionRuntimeDiagnostic, CreateAgentSessionServicesOptions,
            create_agent_session_services,
        },
        model_runtime::{CreateModelRuntimeOptions, ModelRuntime, ModelsPath},
        output_guard::{OutputGuard, OutputSink},
        resource_loader::{DefaultResourceLoaderOptions, InlineExtension},
        sdk::{CreateAgentSessionOptions, create_agent_session},
        session_environment::SessionEnvironment,
        session_manager::{NewSessionOptions, SessionManager, share_session},
    },
    modes::print_mode::{PrintModeIo, PrintModeProcess, ShutdownSignal},
};
use tempfile::TempDir;

use crate::session_support::{Factory, provider_config_for};

#[derive(Default)]
pub struct MemorySink {
    stdout: Mutex<String>,
    stderr: Mutex<String>,
    color: bool,
}

impl MemorySink {
    pub fn colored() -> Self {
        Self {
            color: true,
            ..Self::default()
        }
    }

    pub fn stdout(&self) -> String {
        self.stdout.lock().clone()
    }

    pub fn stderr(&self) -> String {
        self.stderr.lock().clone()
    }
}

impl OutputSink for MemorySink {
    fn write_stdout(&self, text: &str) -> io::Result<()> {
        self.stdout.lock().push_str(text);
        Ok(())
    }

    fn write_stderr(&self, text: &str) -> io::Result<()> {
        self.stderr.lock().push_str(text);
        Ok(())
    }

    fn flush_stdout(&self) -> io::Result<()> {
        Ok(())
    }

    fn stderr_supports_color(&self) -> bool {
        self.color
    }
}

type SignalHandler = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
pub struct FakeProcess {
    handlers: Arc<Mutex<Vec<(usize, ShutdownSignal, SignalHandler)>>>,
    next_id: AtomicUsize,
    exits: Mutex<Vec<i32>>,
    kills: AtomicUsize,
}

impl FakeProcess {
    pub fn emit(&self, signal: ShutdownSignal) {
        let handlers: Vec<SignalHandler> = self
            .handlers
            .lock()
            .iter()
            .filter(|(_, registered, _)| *registered == signal)
            .map(|(_, _, handler)| handler.clone())
            .collect();
        for handler in handlers {
            handler();
        }
    }

    pub fn listener_count(&self, signal: ShutdownSignal) -> usize {
        self.handlers
            .lock()
            .iter()
            .filter(|(_, registered, _)| *registered == signal)
            .count()
    }

    pub fn exits(&self) -> Vec<i32> {
        self.exits.lock().clone()
    }

    pub fn kills(&self) -> usize {
        self.kills.load(Ordering::SeqCst)
    }
}

impl PrintModeProcess for FakeProcess {
    fn on_signal(
        &self,
        signal: ShutdownSignal,
        handler: SignalHandler,
    ) -> Box<dyn FnOnce() + Send> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        self.handlers.lock().push((id, signal, handler));
        let handlers = self.handlers.clone();
        Box::new(move || handlers.lock().retain(|(entry, _, _)| *entry != id))
    }

    fn exit(&self, code: i32) {
        self.exits.lock().push(code);
    }

    fn kill_tracked_detached_children(&self) {
        self.kills.fetch_add(1, Ordering::SeqCst);
    }
}

pub struct PrintIo {
    pub io: PrintModeIo,
    pub sink: Arc<MemorySink>,
    pub process: Arc<FakeProcess>,
}

pub fn print_io() -> PrintIo {
    print_io_with(MemorySink::default())
}

pub fn print_io_with(sink: MemorySink) -> PrintIo {
    let sink = Arc::new(sink);
    let process = Arc::new(FakeProcess::default());
    PrintIo {
        io: PrintModeIo {
            output: OutputGuard::new(sink.clone()),
            process: process.clone(),
        },
        sink,
        process,
    }
}

pub fn environment(root: &Path) -> SessionEnvironment {
    crate::host_support::host_session_environment(root, root)
        .with_app_config(AppConfig::from_package_json("{}").unwrap())
}

pub struct RuntimeSetup {
    pub extension_factories: Vec<Factory>,
    pub cwd: Option<PathBuf>,
    pub session_dir: Option<PathBuf>,
    pub bootstrap_model: bool,
    pub in_memory: bool,
    pub without_auth: bool,
    pub diagnostics: Option<Arc<Mutex<Vec<AgentSessionRuntimeDiagnostic>>>>,
    pub models: Vec<FauxModelDefinition>,
    pub prompt_templates: bool,
    pub replacement_extension_factories: Option<Vec<Factory>>,
    pub configure_environment: Option<Box<dyn FnOnce(SessionEnvironment) -> SessionEnvironment>>,
}

impl Default for RuntimeSetup {
    fn default() -> Self {
        Self {
            extension_factories: Vec::new(),
            cwd: None,
            session_dir: None,
            bootstrap_model: true,
            in_memory: false,
            without_auth: false,
            diagnostics: None,
            prompt_templates: false,
            replacement_extension_factories: None,
            models: vec![
                FauxModelDefinition {
                    id: "faux-1".into(),
                    reasoning: Some(true),
                    ..Default::default()
                },
                FauxModelDefinition {
                    id: "faux-2".into(),
                    reasoning: Some(false),
                    ..Default::default()
                },
            ],
            configure_environment: None,
        }
    }
}

pub struct RuntimeFixture {
    pub runtime: AgentSessionRuntime,
    pub faux: Arc<FauxProviderHandle>,
    pub root: PathBuf,
    pub cwd: PathBuf,
    pub environment: SessionEnvironment,
    _dir: Option<TempDir>,
}

pub fn runtime_factory(
    environment: SessionEnvironment,
    faux: Arc<FauxProviderHandle>,
    extension_factories: Vec<Factory>,
    bootstrap_model: bool,
    without_auth: bool,
    diagnostics: Option<Arc<Mutex<Vec<AgentSessionRuntimeDiagnostic>>>>,
) -> CreateAgentSessionRuntimeFactory {
    runtime_factory_with(
        environment,
        faux,
        extension_factories,
        bootstrap_model,
        without_auth,
        diagnostics,
        false,
    )
}

pub fn runtime_factory_with(
    environment: SessionEnvironment,
    faux: Arc<FauxProviderHandle>,
    extension_factories: Vec<Factory>,
    bootstrap_model: bool,
    without_auth: bool,
    diagnostics: Option<Arc<Mutex<Vec<AgentSessionRuntimeDiagnostic>>>>,
    prompt_templates: bool,
) -> CreateAgentSessionRuntimeFactory {
    Arc::new(move |options: CreateAgentSessionRuntimeOptions| {
        let environment = environment.clone();
        let faux = faux.clone();
        let extension_factories = extension_factories.clone();
        let diagnostics = diagnostics.clone();
        Box::pin(async move {
            let environment = environment.with_cwd(&options.cwd);
            let model = faux.get_model(None).unwrap();
            let mut model_runtime = ModelRuntime::create(
                &environment,
                CreateModelRuntimeOptions {
                    credentials: Some(crate::support::storage([])),
                    models_path: ModelsPath::Disabled,
                    builtin_models: Some(Vec::new()),
                    ..Default::default()
                },
            )
            .await?;
            if !without_auth {
                model_runtime.register_provider(&model.provider, provider_config_for(&faux))?;
                model_runtime.set_runtime_api_key(&model.provider, "faux-key".into());
            }

            let services = create_agent_session_services(
                &environment,
                CreateAgentSessionServicesOptions {
                    cwd: options.cwd.clone(),
                    agent_dir: Some(options.agent_dir.clone()),
                    model_runtime: Some(model_runtime),
                    resource_loader_options: DefaultResourceLoaderOptions {
                        extension_factories: extension_factories
                            .iter()
                            .cloned()
                            .map(InlineExtension::anonymous)
                            .collect(),
                        no_skills: true,
                        no_prompt_templates: !prompt_templates,
                        no_themes: true,
                        no_context_files: true,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )
            .await?;
            let runtime_services = AgentSessionRuntimeServices::from(&services);
            let mut result_diagnostics = services.diagnostics;
            if let Some(extra) = &diagnostics {
                result_diagnostics = extra.lock().clone();
            }
            let created = create_agent_session(
                &environment,
                CreateAgentSessionOptions {
                    cwd: Some(services.cwd),
                    agent_dir: Some(services.agent_dir),
                    model_runtime: Some(services.model_runtime),
                    model: bootstrap_model.then_some(model),
                    resource_loader: Some(Box::new(services.resource_loader)),
                    session_manager: Some(options.session_manager),
                    settings_manager: Some(services.settings_manager),
                    session_start_event: options.session_start_event,
                    ..Default::default()
                },
            )
            .await?;
            Ok(CreateAgentSessionRuntimeResult {
                session: created.session,
                model_fallback_message: created.model_fallback_message,
                services: runtime_services,
                diagnostics: result_diagnostics,
            })
        })
    })
}

pub async fn create_runtime_fixture(setup: RuntimeSetup) -> RuntimeFixture {
    let dir = TempDir::new().unwrap();
    let root = dir.path().to_owned();
    let cwd = setup.cwd.unwrap_or_else(|| root.join("project"));
    std::fs::create_dir_all(&cwd).unwrap();
    let mut environment = environment(&root).with_cwd(&cwd);
    if let Some(configure) = setup.configure_environment {
        environment = configure(environment);
    }

    let faux = Arc::new(faux_provider(RegisterFauxProviderOptions {
        models: setup.models,
        ..Default::default()
    }));
    faux.set_responses(vec![text_step("one"), text_step("two"), text_step("three")]);

    let initial_factory = runtime_factory_with(
        environment.clone(),
        faux.clone(),
        setup.extension_factories,
        setup.bootstrap_model,
        setup.without_auth,
        setup.diagnostics.clone(),
        setup.prompt_templates,
    );
    let factory: CreateAgentSessionRuntimeFactory = match setup.replacement_extension_factories {
        None => initial_factory,
        Some(replacement) => {
            let replacement_factory = runtime_factory_with(
                environment.clone(),
                faux.clone(),
                replacement,
                setup.bootstrap_model,
                setup.without_auth,
                setup.diagnostics,
                setup.prompt_templates,
            );
            let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            Arc::new(move |options| {
                if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    initial_factory(options)
                } else {
                    replacement_factory(options)
                }
            })
        }
    };
    let session_manager = if setup.in_memory {
        SessionManager::in_memory(&environment, NewSessionOptions::default(), Vec::new()).unwrap()
    } else {
        SessionManager::create(
            &environment,
            setup.session_dir.as_deref(),
            NewSessionOptions::default(),
        )
        .unwrap()
    };
    let runtime = create_agent_session_runtime(
        environment.clone(),
        factory,
        CreateAgentSessionRuntimeOptions {
            cwd: cwd.clone(),
            agent_dir: root.join("agent"),
            session_manager: share_session(session_manager),
            session_start_event: None,
            project_trust_context: None,
        },
    )
    .await
    .unwrap();
    RuntimeFixture {
        runtime,
        faux,
        root,
        cwd,
        environment,
        _dir: Some(dir),
    }
}

pub fn text_step(text: &str) -> FauxResponseStep {
    pixy_ai::providers::faux::faux_assistant_message(text, Default::default()).into()
}
