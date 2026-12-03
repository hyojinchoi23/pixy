use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use futures::{FutureExt, future::BoxFuture};
use pixy_ai::auth::types::AuthResultValue;
use pixy_mcp::{
    abort::AbortSignal,
    auth_provider::SharedFetch,
    naming::mcp_namespace,
    oauth::{
        ClientRegistration, LoopbackSignInListenOptions, LoopbackSignInWaitOptions,
        McpAuthProvider, McpAuthProviderOptions, McpAuthorizationResponse,
        McpClientMetadataDocuments, McpOAuthServerStore, McpOAuthSettings, McpOAuthState,
        McpOAuthStateStore, McpSignInOptions, McpSignInStart, OAuthCallbackPage, OAuthChallenge,
        OAuthFailure, OAuthFlowResult, RenderPage, complete_mcp_sign_in, create_mcp_auth_provider,
        listen_for_loopback_sign_in, start_mcp_sign_in, wait_for_loopback_sign_in,
    },
    protocol::jsonrpc::McpFailure,
};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::core::{
    auth_storage::{
        AuthStorageBackend, AuthStorageContext, FileAuthStorageBackend, InMemoryAuthStorageBackend,
    },
    mcp_servers::is_client_metadata_document_callback,
};

const REFRESH_LOCK_STALE: Duration = Duration::from_secs(20);
const REFRESH_LOCK_RETRY: Duration = Duration::from_millis(100);
const REFRESH_LOCK_RETRIES: u32 = 250;

type StoredStates = Map<String, Value>;

fn parse_states(content: Option<&str>) -> Result<StoredStates, String> {
    let Some(content) = content.filter(|content| !crate::utils::text::trim_js(content).is_empty())
    else {
        return Ok(StoredStates::new());
    };
    match serde_json::from_str::<Value>(content).map_err(|error| error.to_string())? {
        Value::Object(states) => Ok(states),
        _ => Ok(StoredStates::new()),
    }
}

fn serialize_states(states: &StoredStates) -> String {
    let text = serde_json::to_string_pretty(states)
        .expect("INFALLIBLE: stored states hold only JSON values");
    format!("{text}\n")
}

fn store_keys(name: &str, server_url: &str) -> (String, String) {
    let legacy_key = url::Url::parse(server_url)
        .map(|url| url.to_string())
        .unwrap_or_else(|_| server_url.to_owned());
    (format!("{}|{legacy_key}", mcp_namespace(name)), legacy_key)
}

type LockedUpdate<'a> = dyn FnMut(Option<&str>) -> Result<Option<String>, String> + 'a;

trait StateBackend: Send + Sync {
    fn locked(&self, update: &mut LockedUpdate<'_>) -> Result<(), String>;
}

struct Backend<B>(B);

fn locked_with<B: AuthStorageBackend>(
    backend: &B,
    update: &mut LockedUpdate<'_>,
) -> Result<(), String> {
    let result: AuthResultValue<()> = backend.with_lock(|input| {
        let next = update(input.content.as_deref()).map_err(|message| {
            pixy_ai::auth::types::AuthError::new(pixy_ai::auth::types::AuthErrorKind::Io, message)
        })?;
        Ok(crate::core::auth_storage::LockResult { result: (), next })
    });
    result.map_err(|error| error.message)
}

impl<B: AuthStorageBackend> StateBackend for Backend<B> {
    fn locked(&self, update: &mut LockedUpdate<'_>) -> Result<(), String> {
        locked_with(&self.0, update)
    }
}

struct SharedBackend<B>(Arc<B>);

impl<B: AuthStorageBackend> StateBackend for SharedBackend<B> {
    fn locked(&self, update: &mut LockedUpdate<'_>) -> Result<(), String> {
        locked_with(&*self.0, update)
    }
}

pub struct McpOAuthCredentialStore {
    backend: Arc<dyn StateBackend>,
    lock_dir: Option<PathBuf>,
}

fn failure(message: impl Into<String>) -> McpFailure {
    McpFailure::other(message)
}

impl McpOAuthCredentialStore {
    pub fn file(agent_dir: &Path, context: &AuthStorageContext) -> Result<Self, String> {
        let backend = FileAuthStorageBackend::new(agent_dir.join("mcp-auth.json"), context)
            .map_err(|error| error.message)?;
        Ok(Self {
            backend: Arc::new(Backend(backend)),
            lock_dir: Some(agent_dir.to_owned()),
        })
    }

    pub fn with_backend(backend: impl AuthStorageBackend, lock_dir: Option<PathBuf>) -> Self {
        Self {
            backend: Arc::new(Backend(backend)),
            lock_dir,
        }
    }

    pub fn with_shared_backend<B: AuthStorageBackend>(
        backend: Arc<B>,
        lock_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            backend: Arc::new(SharedBackend(backend)),
            lock_dir,
        }
    }

    pub fn in_memory() -> Self {
        Self::with_backend(InMemoryAuthStorageBackend::default(), None)
    }

    pub fn for_server(
        self: &Arc<Self>,
        name: &str,
        server_url: &str,
    ) -> Arc<dyn McpOAuthServerStore> {
        let (key, legacy_key) = store_keys(name, server_url);
        Arc::new(ServerStore {
            store: self.clone(),
            key,
            legacy_key,
        })
    }

    pub fn tokens(&self, name: &str, server_url: &str) -> Option<pixy_mcp::oauth::OAuthTokens> {
        let (key, legacy_key) = store_keys(name, server_url);
        let mut found = None;
        let _ = self.backend.locked(&mut |current| {
            let states = parse_states(current)?;
            found = states
                .get(&key)
                .or_else(|| states.get(&legacy_key))
                .and_then(|state| serde_json::from_value::<McpOAuthState>(state.clone()).ok())
                .and_then(|state| state.tokens);
            Ok(None)
        });
        found
    }

    pub fn remove(&self, name: &str, server_url: &str) -> Result<bool, String> {
        let (key, legacy_key) = store_keys(name, server_url);
        let mut removed = false;
        self.backend.locked(&mut |current| {
            let mut states = parse_states(current)?;
            let stored = if states.contains_key(&key) {
                Some(key.clone())
            } else if states.contains_key(&legacy_key) {
                Some(legacy_key.clone())
            } else {
                None
            };
            let Some(stored) = stored else {
                return Ok(None);
            };
            states.shift_remove(&stored);
            removed = true;
            Ok(Some(serialize_states(&states)))
        })?;
        Ok(removed)
    }

    fn write(&self, update: impl Fn(&mut StoredStates)) -> Result<(), String> {
        self.backend.locked(&mut |current| {
            let mut states = parse_states(current)?;
            update(&mut states);
            Ok(Some(serialize_states(&states)))
        })
    }
}

struct ServerStore {
    store: Arc<McpOAuthCredentialStore>,
    key: String,
    legacy_key: String,
}

impl McpOAuthStateStore for ServerStore {
    fn load(&self) -> BoxFuture<'_, Result<Option<McpOAuthState>, McpFailure>> {
        async move {
            let mut loaded = None;
            self.store
                .backend
                .locked(&mut |current| {
                    let mut states = parse_states(current)?;
                    if states.contains_key(&self.key) || !states.contains_key(&self.legacy_key) {
                        loaded = states.get(&self.key).cloned();
                        return Ok(None);
                    }
                    let moved = states.shift_remove(&self.legacy_key).unwrap_or(Value::Null);
                    states.insert(self.key.clone(), moved.clone());
                    loaded = Some(moved);
                    Ok(Some(serialize_states(&states)))
                })
                .map_err(failure)?;
            loaded
                .map(|state| {
                    serde_json::from_value(state).map_err(|error| failure(error.to_string()))
                })
                .transpose()
        }
        .boxed()
    }

    fn save(&self, state: McpOAuthState) -> BoxFuture<'_, Result<(), McpFailure>> {
        async move {
            let value = serde_json::to_value(&state).map_err(|error| failure(error.to_string()))?;
            self.store
                .write(|states| {
                    states.insert(self.key.clone(), value.clone());
                })
                .map_err(failure)
        }
        .boxed()
    }
}

impl McpOAuthServerStore for ServerStore {
    fn with_refresh_lock<'a>(
        &'a self,
        task: BoxFuture<'a, Result<OAuthFlowResult, McpFailure>>,
    ) -> BoxFuture<'a, Result<OAuthFlowResult, McpFailure>> {
        async move {
            let Some(lock_dir) = &self.store.lock_dir else {
                return task.await;
            };
            let _lock = acquire_refresh_lock(lock_dir, &self.key).await?;
            task.await
        }
        .boxed()
    }
}

struct RefreshLock {
    dir: PathBuf,
    token: String,
    updater: tokio::task::JoinHandle<()>,
}

const LOCK_OWNER_FILE: &str = "owner";

fn with_lock_guard<T>(dir: &Path, task: impl FnOnce() -> T) -> T {
    let mut guard_name = dir.as_os_str().to_owned();
    guard_name.push(".guard");
    let guard = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(PathBuf::from(guard_name))
        .ok();
    if let Some(guard) = &guard {
        let _ = guard.lock();
    }
    let result = task();
    if let Some(guard) = &guard {
        let _ = guard.unlock();
    }
    result
}

fn lock_is_owned(dir: &Path, token: &str) -> bool {
    fs::read_to_string(dir.join(LOCK_OWNER_FILE)).is_ok_and(|owner| owner == token)
}

#[cfg(windows)]
fn touch_lock_dir(dir: &Path, now: SystemTime) -> std::io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    fs::OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)?
        .set_modified(now)
}

#[cfg(not(windows))]
fn touch_lock_dir(dir: &Path, now: SystemTime) -> std::io::Result<()> {
    fs::File::open(dir)?.set_modified(now)
}

impl Drop for RefreshLock {
    fn drop(&mut self) {
        self.updater.abort();
        with_lock_guard(&self.dir, || {
            if lock_is_owned(&self.dir, &self.token) {
                let _ = fs::remove_file(self.dir.join(LOCK_OWNER_FILE));
                let _ = fs::remove_dir(&self.dir);
            }
        });
    }
}

fn lock_is_stale(dir: &Path) -> bool {
    fs::metadata(dir)
        .and_then(|metadata| metadata.modified())
        .is_ok_and(|modified| {
            SystemTime::now()
                .duration_since(modified)
                .is_ok_and(|age| age > REFRESH_LOCK_STALE)
        })
}

async fn acquire_refresh_lock(lock_dir: &Path, key: &str) -> Result<RefreshLock, McpFailure> {
    fs::create_dir_all(lock_dir).map_err(|error| failure(error.to_string()))?;
    let hash = hex::encode(Sha256::digest(key.as_bytes()));
    let dir = lock_dir.join(format!("mcp-auth-refresh-{}.lock", &hash[..16]));
    for attempt in 0..=REFRESH_LOCK_RETRIES {
        match fs::create_dir(&dir) {
            Ok(()) => {
                let token = uuid::Uuid::new_v4().to_string();
                if let Err(error) = fs::write(dir.join(LOCK_OWNER_FILE), &token) {
                    let _ = fs::remove_dir_all(&dir);
                    return Err(failure(error.to_string()));
                }
                let updated = dir.clone();
                let owner = token.clone();
                let updater = tokio::spawn(async move {
                    loop {
                        tokio::time::sleep(REFRESH_LOCK_STALE / 2).await;
                        if !lock_is_owned(&updated, &owner) {
                            return;
                        }
                        let _ = touch_lock_dir(&updated, SystemTime::now());
                    }
                });
                return Ok(RefreshLock {
                    dir,
                    token,
                    updater,
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let reclaimed = with_lock_guard(&dir, || {
                    let stale = lock_is_stale(&dir);
                    if stale {
                        let _ = fs::remove_dir_all(&dir);
                    }
                    stale
                });
                if reclaimed {
                    continue;
                }
                if attempt == REFRESH_LOCK_RETRIES {
                    return Err(OAuthFailure::RefreshLockBusy.into());
                }
                tokio::time::sleep(REFRESH_LOCK_RETRY).await;
            }
            Err(error) => return Err(failure(error.to_string())),
        }
    }
    Err(OAuthFailure::RefreshLockBusy.into())
}

pub struct PiClientMetadataDocuments;

impl McpClientMetadataDocuments for PiClientMetadataDocuments {
    fn base_url(&self) -> String {
        "https://pi.dev/oauth".to_owned()
    }

    fn lists_redirect_url(&self, redirect_url: &str) -> bool {
        is_client_metadata_document_callback(Some(redirect_url))
    }
}

pub fn pi_settings(settings: McpOAuthSettings, app_name: &str) -> McpOAuthSettings {
    let auto = matches!(
        settings.client_registration,
        None | Some(ClientRegistration::Auto)
    );
    if auto && app_name != "pi" {
        McpOAuthSettings {
            client_registration: Some(ClientRegistration::Dcr),
            ..settings
        }
    } else {
        settings
    }
}

pub struct McpAuthProviderParams {
    pub server_url: String,
    pub store: Arc<dyn McpOAuthServerStore>,
    pub settings: Arc<dyn Fn() -> Result<McpOAuthSettings, McpFailure> + Send + Sync>,
    pub on_challenge: Arc<dyn Fn(OAuthChallenge) + Send + Sync>,
    pub app_name: String,
    pub fetch: Option<SharedFetch>,
}

pub fn create_pi_mcp_auth_provider(params: McpAuthProviderParams) -> Arc<McpAuthProvider> {
    let app_name = params.app_name.clone();
    let settings = params.settings;
    create_mcp_auth_provider(McpAuthProviderOptions {
        server_url: params.server_url,
        store: params.store,
        client_name: params.app_name,
        client_metadata_documents: Some(Arc::new(PiClientMetadataDocuments)),
        fetch: params.fetch,
        settings: Arc::new(move || settings().map(|settings| pi_settings(settings, &app_name))),
        on_challenge: params.on_challenge,
        redirect_url: None,
    })
}

pub trait McpSignInPrompt: Send + Sync {
    fn show_authorization_url(&self, url: &url::Url);
    fn prompt_for_redirect_url(&self, signal: AbortSignal) -> BoxFuture<'static, Option<String>>;
}

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn logo_svg() -> String {
    format!(
        r##"<svg xmlns="http:{slash}{slash}www.w3.org{slash}2000{slash}svg" viewBox="0 0 800 800" aria-hidden="true"><path fill="#F09082" d="M165.29 165.29H517.36V400H400V282.65H165.29Z"/><path fill="#4D9ABF" d="M165.29 282.65H282.65V400H400V517.36H282.65V634.72H165.29Z"/><path fill="#F1BE58" d="M517.36 400H634.72V634.72H517.36Z"/></svg>"##,
        slash = '/'
    )
}

const PAGE_STYLE: &str = r#"    :root {
      --text: #fafafa;
      --text-dim: #a1a1aa;
      --page-bg: #09090b;
      --font-sans: ui-sans-serif, system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, "Helvetica Neue", Arial, "Noto Sans", sans-serif, "Apple Color Emoji", "Segoe UI Emoji", "Segoe UI Symbol", "Noto Color Emoji";
      --font-mono: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, "Liberation Mono", "Courier New", monospace;
    }
    * { box-sizing: border-box; }
    html { color-scheme: dark; }
    body {
      margin: 0;
      min-height: 100vh;
      display: flex;
      align-items: center;
      justify-content: center;
      padding: 24px;
      background: var(--page-bg);
      color: var(--text);
      font-family: var(--font-sans);
      text-align: center;
    }
    main {
      width: 100%;
      max-width: 560px;
      display: flex;
      flex-direction: column;
      align-items: center;
      justify-content: center;
    }
    .logo {
      width: 72px;
      height: 72px;
      display: block;
      margin-bottom: 24px;
    }
    h1 {
      margin: 0 0 10px;
      font-size: 28px;
      line-height: 1.15;
      font-weight: 650;
      color: var(--text);
    }
    p {
      margin: 0;
      line-height: 1.7;
      color: var(--text-dim);
      font-size: 15px;
    }
    .details {
      margin-top: 16px;
      font-family: var(--font-mono);
      font-size: 13px;
      color: var(--text-dim);
      white-space: pre-wrap;
      word-break: break-word;
    }"#;

fn render_page(title: &str, heading: &str, message: &str, details: Option<&str>) -> String {
    let title = escape_html(title);
    let heading = escape_html(heading);
    let message = escape_html(message);
    let details = details
        .filter(|details| !details.is_empty())
        .map(|details| format!("<div class=\"details\">{}</div>", escape_html(details)))
        .unwrap_or_default();
    let logo = logo_svg();
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n  <meta charset=\"utf-8\" />\n  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\" />\n  <title>{title}</title>\n  <style>\n{PAGE_STYLE}\n  </style>\n</head>\n<body>\n  <main>\n    <div class=\"logo\">{logo}</div>\n    <h1>{heading}</h1>\n    <p>{message}</p>\n    {details}\n  </main>\n</body>\n</html>"
    )
}

pub fn render_callback_page(page: &OAuthCallbackPage) -> String {
    match page {
        OAuthCallbackPage::Ok => render_page(
            "Authentication successful",
            "Authentication successful",
            "Signed in to the MCP server. You may now close this page.",
            None,
        ),
        OAuthCallbackPage::Failed { message, details } => render_page(
            "Authentication failed",
            "Authentication failed",
            message,
            details.as_deref(),
        ),
    }
}

pub struct SignInMcpServerOptions {
    pub server_url: String,
    pub store: Arc<dyn McpOAuthServerStore>,
    pub settings: McpOAuthSettings,
    pub challenge: Option<OAuthChallenge>,
    pub prompt: Arc<dyn McpSignInPrompt>,
    pub signal: Option<AbortSignal>,
    pub app_name: String,
    pub fetch: Option<SharedFetch>,
}

pub async fn sign_in_mcp_server(options: SignInMcpServerOptions) -> Result<(), McpFailure> {
    let settings = pi_settings(options.settings, &options.app_name);
    let documents: Arc<dyn McpClientMetadataDocuments> = Arc::new(PiClientMetadataDocuments);
    let render_page: RenderPage = Arc::new(render_callback_page);
    let loopback = listen_for_loopback_sign_in(LoopbackSignInListenOptions {
        server_url: options.server_url.clone(),
        store: options.store.clone(),
        settings: settings.clone(),
        client_metadata_documents: Some(documents.clone()),
        render_page: Some(render_page),
    })
    .await?;
    let result = async {
        let mut sign_in = McpSignInOptions::new(
            options.server_url.clone(),
            options.store.clone(),
            loopback.redirect_url.clone(),
            options.app_name.clone(),
        );
        sign_in.settings = settings;
        sign_in.client_metadata_documents = Some(documents);
        sign_in.challenge = options.challenge.clone();
        sign_in.signal = options.signal.clone();
        sign_in.fetch = options.fetch.clone();
        let authorization = match start_mcp_sign_in(&sign_in).await? {
            McpSignInStart::Authorized => return Ok(()),
            McpSignInStart::Redirect(authorization) => authorization,
        };
        let url = url::Url::parse(&authorization.authorization_url)
            .map_err(|error| failure(error.to_string()))?;
        options.prompt.show_authorization_url(&url);
        let prompt = options.prompt.clone();
        let response: McpAuthorizationResponse =
            wait_for_loopback_sign_in(LoopbackSignInWaitOptions {
                callback: &loopback.callback,
                authorization: &authorization,
                prompt_for_redirect_url: Some(Arc::new(move |signal| {
                    let prompt = prompt.clone();
                    async move { Ok(prompt.prompt_for_redirect_url(signal).await) }.boxed()
                })),
                signal: options.signal.clone(),
            })
            .await?;
        complete_mcp_sign_in(&sign_in, &authorization, &response).await
    }
    .await;
    loopback.callback.close().await;
    result
}
