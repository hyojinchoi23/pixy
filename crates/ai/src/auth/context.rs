use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{
    types::{ProviderEnv, StreamError},
    utils::http::{ExtraCa, HttpConfig, resolve_http_config},
};

use super::types::AuthContext;

pub struct EnvContext<F> {
    env: F,
    home_dir: Option<PathBuf>,
    working_dir: Option<PathBuf>,
    http: HttpSettingsSource,
    extra_ca: Arc<ExtraCa>,
}

pub type HttpSettingsSource = Arc<dyn Fn() -> (Option<String>, Option<u64>) + Send + Sync>;

impl<F> EnvContext<F> {
    pub fn new(env: F, home_dir: Option<PathBuf>) -> Self {
        Self {
            env,
            home_dir,
            working_dir: None,
            http: Arc::new(|| (None, None)),
            extra_ca: Arc::default(),
        }
    }

    pub fn with_http(mut self, proxy: Option<String>, idle_timeout_ms: Option<u64>) -> Self {
        self.http = Arc::new(move || (proxy.clone(), idle_timeout_ms));
        self
    }

    pub fn with_http_source(mut self, source: HttpSettingsSource) -> Self {
        self.http = source;
        self
    }

    pub fn with_extra_ca(mut self, extra_ca: Arc<ExtraCa>) -> Self {
        self.extra_ca = extra_ca;
        self
    }

    pub fn with_working_dir(mut self, working_dir: PathBuf) -> Self {
        self.working_dir = Some(working_dir);
        self
    }
}

impl<F: Fn(&str) -> Option<String> + Send + Sync> AuthContext for EnvContext<F> {
    fn env(&self, name: &str) -> Option<String> {
        self.raw_env(name).filter(|value| !value.trim().is_empty())
    }

    fn raw_env(&self, name: &str) -> Option<String> {
        (self.env)(name)
    }

    fn http_config(&self) -> Result<HttpConfig, StreamError> {
        let (proxy, idle_timeout_ms) = (self.http)();
        resolve_http_config(
            proxy.as_deref(),
            idle_timeout_ms,
            &|name| self.raw_env(name),
            self.extra_ca.get(
                self.raw_env("NODE_EXTRA_CA_CERTS").as_deref(),
                self.working_dir.as_deref(),
            ),
        )
    }

    fn file_exists(&self, path: &str) -> bool {
        match path.strip_prefix('~') {
            Some(relative) => self.home_dir.as_ref().is_some_and(|home| {
                let path = if relative.starts_with(std::path::is_separator) {
                    home.join(relative.trim_start_matches(std::path::is_separator))
                } else {
                    let mut path = home.clone().into_os_string();
                    path.push(relative);
                    PathBuf::from(path)
                };
                path.exists()
            }),
            None => {
                let path = Path::new(path);
                if path.is_absolute() {
                    path.exists()
                } else {
                    self.working_dir
                        .as_ref()
                        .is_some_and(|cwd| cwd.join(path).exists())
                }
            }
        }
    }
}

pub struct EmptyAuthContext;
impl AuthContext for EmptyAuthContext {}

pub(crate) struct OverlayAuthContext<'a> {
    pub base: &'a dyn AuthContext,
    pub env: Option<&'a ProviderEnv>,
}

impl AuthContext for OverlayAuthContext<'_> {
    fn env(&self, name: &str) -> Option<String> {
        self.env
            .and_then(|env| env.get(name))
            .filter(|value| !value.is_empty())
            .cloned()
            .or_else(|| self.base.env(name))
    }

    fn file_exists(&self, path: &str) -> bool {
        self.base.file_exists(path)
    }

    fn http_config(&self) -> Result<HttpConfig, StreamError> {
        self.base.http_config()
    }
}
