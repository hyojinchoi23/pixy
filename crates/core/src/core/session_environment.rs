use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::config::AppConfig;

use super::session_manager::{DefaultSessionStorage, SessionStorageFactory};
use super::tools::file_mutation_queue::FileMutationQueue;

type EnvLookup = dyn Fn(&str) -> Option<String> + Send + Sync;

const WELL_KNOWN_ENV_NAMES: [&str; 29] = [
    "PATH",
    "Path",
    "HOME",
    "USERPROFILE",
    "USER",
    "USERNAME",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TERM",
    "TMPDIR",
    "TEMP",
    "TMP",
    "SystemRoot",
    "SystemDrive",
    "ComSpec",
    "PATHEXT",
    "windir",
    "APPDATA",
    "LOCALAPPDATA",
    "ProgramData",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "XDG_RUNTIME_DIR",
    "SYSTEMROOT",
    "COMSPEC",
    "WINDIR",
];

#[derive(Clone)]
pub struct SessionEnvironment {
    cwd: PathBuf,
    home_dir: PathBuf,
    env: Arc<EnvLookup>,
    file_mutation_queue: FileMutationQueue,
    app_config: Arc<AppConfig>,
    agent_dir_override: Option<PathBuf>,
    session_storage: Option<Arc<dyn SessionStorageFactory>>,
    env_snapshot: Option<Arc<Vec<(String, String)>>>,
    stdin_is_tty: bool,
    stdout_is_tty: bool,
}

impl SessionEnvironment {
    pub fn new(
        cwd: impl Into<PathBuf>,
        home_dir: impl Into<PathBuf>,
        env: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            cwd: cwd.into(),
            home_dir: home_dir.into(),
            env: Arc::new(env),
            file_mutation_queue: FileMutationQueue::new(),
            app_config: Arc::default(),
            agent_dir_override: None,
            session_storage: None,
            env_snapshot: None,
            stdin_is_tty: false,
            stdout_is_tty: false,
        }
    }

    pub fn with_file_mutation_queue(mut self, queue: FileMutationQueue) -> Self {
        self.file_mutation_queue = queue;
        self
    }

    pub fn file_mutation_queue(&self) -> FileMutationQueue {
        self.file_mutation_queue.clone()
    }

    pub fn with_app_config(mut self, app_config: AppConfig) -> Self {
        self.app_config = Arc::new(app_config);
        self
    }

    pub fn app_config(&self) -> &AppConfig {
        &self.app_config
    }

    pub fn with_session_storage(mut self, factory: impl SessionStorageFactory + 'static) -> Self {
        self.session_storage = Some(Arc::new(factory));
        self
    }

    pub fn session_storage(&self) -> &dyn SessionStorageFactory {
        self.session_storage
            .as_deref()
            .unwrap_or(&DefaultSessionStorage)
    }

    /// Every variable of the session environment, for hosts that can list them. Child processes get exactly
    /// these (ADR-048), so a single-session CLI hands its children the same environment Pi does.
    pub fn with_env_snapshot(mut self, vars: impl IntoIterator<Item = (String, String)>) -> Self {
        self.env_snapshot = Some(Arc::new(vars.into_iter().collect()));
        self
    }

    /// The whole session environment with the agent directory override applied, or `None` when the host only
    /// gave a lookup function.
    pub fn env_snapshot(&self) -> Option<Vec<(String, String)>> {
        let vars = self.env_snapshot.as_ref()?;
        let agent_dir_name = self.app_config.env_agent_dir();
        let mut out: Vec<(String, String)> = vars
            .iter()
            .filter(|(name, _)| self.agent_dir_override.is_none() || name != agent_dir_name)
            .cloned()
            .collect();
        if let Some(dir) = &self.agent_dir_override {
            out.push((
                agent_dir_name.to_owned(),
                dir.to_string_lossy().into_owned(),
            ));
        }
        Some(out)
    }

    pub fn with_cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = cwd.into();
        self
    }

    pub fn with_agent_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.agent_dir_override = Some(path.into());
        self
    }

    pub fn with_tty(mut self, stdin_is_tty: bool, stdout_is_tty: bool) -> Self {
        self.stdin_is_tty = stdin_is_tty;
        self.stdout_is_tty = stdout_is_tty;
        self
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub fn home_dir(&self) -> &Path {
        &self.home_dir
    }

    pub fn env(&self, name: &str) -> Option<String> {
        if name == self.app_config.env_agent_dir()
            && let Some(dir) = &self.agent_dir_override
        {
            return Some(dir.to_string_lossy().into_owned());
        }
        (self.env)(name)
    }

    pub fn env_vars(&self) -> Vec<(String, String)> {
        self.env_snapshot().unwrap_or_else(|| {
            WELL_KNOWN_ENV_NAMES
                .iter()
                .filter_map(|name| self.env(name).map(|value| ((*name).to_owned(), value)))
                .collect()
        })
    }

    pub fn stdin_is_tty(&self) -> bool {
        self.stdin_is_tty
    }

    pub fn stdout_is_tty(&self) -> bool {
        self.stdout_is_tty
    }

    pub(crate) fn agent_dir_override(&self) -> Option<&Path> {
        self.agent_dir_override.as_deref()
    }

    pub(crate) fn set_agent_dir(&mut self, path: PathBuf) {
        self.agent_dir_override = Some(path);
    }
}
