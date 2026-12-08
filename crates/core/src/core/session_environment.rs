use std::{
    borrow::Cow,
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use chrono::{DateTime, FixedOffset, Local, Utc};
use pixy_identity::{
    APP_CONFIG_DIR, ENV_AI_AGENT, ENV_CODING_AGENT, EnvKey,
    product_env::{ProductEnv, resolve_agent_dir},
};
use uuid::Uuid;

use crate::{
    config::{AppConfig, get_home_agent_dir},
    utils::paths::strip_verbatim_prefix,
};

use super::session_manager::{DefaultSessionStorage, SessionStorageFactory};
use super::tools::file_mutation_queue::FileMutationQueue;

type EnvLookup = dyn Fn(&str) -> Option<String> + Send + Sync;
type PromptClock = dyn Fn() -> DateTime<FixedOffset> + Send + Sync;
type SessionClock = dyn Fn() -> DateTime<Utc> + Send + Sync;
type SessionIdProvider = dyn Fn(SessionIdKind) -> Uuid + Send + Sync;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionIdKind {
    Header,
    Entry,
}

fn system_executable_path() -> io::Result<PathBuf> {
    std::env::current_exe()
}

fn system_prompt_date() -> DateTime<FixedOffset> {
    Local::now().fixed_offset()
}

pub(super) fn system_session_time() -> DateTime<Utc> {
    DateTime::from(SystemTime::now())
}

pub(super) fn system_session_id(kind: SessionIdKind) -> Uuid {
    match kind {
        SessionIdKind::Header => Uuid::now_v7(),
        SessionIdKind::Entry => Uuid::new_v4(),
    }
}

const WELL_KNOWN_ENV_NAMES: [&str; 31] = [
    ENV_AI_AGENT,
    ENV_CODING_AGENT,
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
    executable_path: Arc<io::Result<PathBuf>>,
    prompt_clock: Arc<PromptClock>,
    session_clock: Arc<SessionClock>,
    session_id_provider: Arc<SessionIdProvider>,
    agent_dir_override: Option<PathBuf>,
    session_storage: Option<Arc<dyn SessionStorageFactory>>,
    env_snapshot: Option<Arc<Vec<(String, String)>>>,
    stdin_is_tty: bool,
    stdout_is_tty: bool,
    http_proxy: Option<String>,
    http_idle_timeout_ms: Option<u64>,
    extra_ca: Arc<pixy_ai::utils::http::ExtraCa>,
}

impl SessionEnvironment {
    pub fn new(
        cwd: impl Into<PathBuf>,
        home_dir: impl Into<PathBuf>,
        env: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            cwd: strip_verbatim_prefix(&cwd.into()),
            home_dir: strip_verbatim_prefix(&home_dir.into()),
            env: Arc::new(env),
            file_mutation_queue: FileMutationQueue::new(),
            app_config: Arc::default(),
            executable_path: Arc::new(system_executable_path()),
            prompt_clock: Arc::new(system_prompt_date),
            session_clock: Arc::new(system_session_time),
            session_id_provider: Arc::new(system_session_id),
            agent_dir_override: None,
            session_storage: None,
            env_snapshot: None,
            stdin_is_tty: false,
            stdout_is_tty: false,
            http_proxy: None,
            http_idle_timeout_ms: None,
            extra_ca: Arc::default(),
        }
    }

    pub fn extra_ca(&self) -> Arc<pixy_ai::utils::http::ExtraCa> {
        self.extra_ca.clone()
    }

    pub fn extra_ca_load_count(&self) -> usize {
        self.extra_ca.load_count()
    }

    pub fn with_http(mut self, proxy: Option<String>, idle_timeout_ms: Option<u64>) -> Self {
        self.http_proxy = proxy;
        self.http_idle_timeout_ms = idle_timeout_ms;
        self
    }

    pub fn http_proxy_setting(&self) -> Option<&str> {
        self.http_proxy.as_deref()
    }

    pub fn http_idle_timeout_ms(&self) -> Option<u64> {
        self.http_idle_timeout_ms
    }

    pub fn http_config(
        &self,
    ) -> Result<pixy_ai::utils::http::HttpConfig, pixy_ai::types::StreamError> {
        pixy_ai::utils::http::resolve_http_config(
            self.http_proxy.as_deref(),
            self.http_idle_timeout_ms,
            &|name| self.env(name),
            self.extra_ca
                .get(self.env("NODE_EXTRA_CA_CERTS").as_deref(), Some(&self.cwd)),
        )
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

    pub fn with_executable_path(mut self, executable_path: io::Result<PathBuf>) -> Self {
        self.executable_path = Arc::new(executable_path);
        self
    }

    pub fn executable_path(&self) -> io::Result<PathBuf> {
        match self.executable_path.as_ref() {
            Ok(path) => Ok(path.clone()),
            Err(error) => Err(io::Error::new(error.kind(), error.to_string())),
        }
    }

    pub fn with_host_sources_from(mut self, template: &Self) -> Self {
        self.executable_path = template.executable_path.clone();
        self.prompt_clock = template.prompt_clock.clone();
        self.session_clock = template.session_clock.clone();
        self.session_id_provider = template.session_id_provider.clone();
        self
    }

    pub fn with_prompt_clock(
        mut self,
        clock: impl Fn() -> DateTime<FixedOffset> + Send + Sync + 'static,
    ) -> Self {
        self.prompt_clock = Arc::new(clock);
        self
    }

    pub fn prompt_date(&self) -> DateTime<FixedOffset> {
        (self.prompt_clock)()
    }

    pub fn with_session_clock(
        mut self,
        clock: impl Fn() -> DateTime<Utc> + Send + Sync + 'static,
    ) -> Self {
        self.session_clock = Arc::new(clock);
        self
    }

    pub fn with_session_id_provider(
        mut self,
        provider: impl Fn(SessionIdKind) -> Uuid + Send + Sync + 'static,
    ) -> Self {
        self.session_id_provider = Arc::new(provider);
        self
    }

    pub(crate) fn session_time(&self) -> DateTime<Utc> {
        (self.session_clock)()
    }

    pub(crate) fn session_id(&self, kind: SessionIdKind) -> Uuid {
        (self.session_id_provider)(kind)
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

    /// Layers variables over the environment, the way a process sets `process.env` for itself and its children.
    pub fn with_env_overrides(mut self, overrides: &[(&str, &str)]) -> Self {
        let owned: Vec<(String, String)> = overrides
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        let inner = self.env.clone();
        let lookup = owned.clone();
        self.env = Arc::new(move |name| {
            lookup
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
                .or_else(|| inner(name))
        });
        if let Some(snapshot) = &self.env_snapshot {
            let mut vars: Vec<(String, String)> = snapshot
                .iter()
                .filter(|(name, _)| !owned.iter().any(|(key, _)| key == name))
                .cloned()
                .collect();
            vars.extend(owned);
            self.env_snapshot = Some(Arc::new(vars));
        }
        self
    }

    /// Hides variables from lookups and from the snapshot children inherit.
    pub fn with_env_removed(mut self, names: &[&str]) -> Self {
        let hidden: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
        let inner = self.env.clone();
        let lookup = hidden.clone();
        self.env = Arc::new(move |name| {
            if lookup.iter().any(|hidden| hidden == name) {
                None
            } else {
                inner(name)
            }
        });
        if let Some(snapshot) = &self.env_snapshot {
            let vars: Vec<(String, String)> = snapshot
                .iter()
                .filter(|(name, _)| !hidden.contains(name))
                .cloned()
                .collect();
            self.env_snapshot = Some(Arc::new(vars));
        }
        self
    }

    pub fn with_cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = strip_verbatim_prefix(&cwd.into());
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

    pub fn product_env<'a>(
        &'a self,
    ) -> ProductEnv<impl Fn(&str) -> Option<String> + 'a, impl Fn(EnvKey) -> Cow<'a, str>> {
        ProductEnv::with_key_names(
            |name: &str| self.env(name),
            |key| Cow::Borrowed(self.app_config.env_key_name(key)),
        )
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

    pub(crate) fn agent_dir(&self) -> io::Result<PathBuf> {
        if let Some(dir) = &self.agent_dir_override {
            return Ok(dir.clone());
        }
        let value = self.env(self.app_config.env_agent_dir());
        if value.as_deref().is_none_or(str::is_empty)
            && self.app_config.config_dir_name() != APP_CONFIG_DIR
        {
            return Ok(get_home_agent_dir(self));
        }
        resolve_agent_dir(
            value.as_deref().map(OsStr::new),
            Some(self.home_dir()),
            None,
        )
    }

    pub(crate) fn set_agent_dir(&mut self, path: PathBuf) {
        self.agent_dir_override = Some(path);
    }
}
