use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use futures::{
    FutureExt,
    future::{BoxFuture, Shared},
};
use parking_lot::Mutex;
use pixy_mcp::{
    abort::AbortController,
    auth_provider::AuthProvider,
    client::{McpClient, McpClientOptions, McpListenOptions, McpRequestOptions, McpRoots},
    oauth::{McpAuthProvider, McpOAuthSettings, OAuthChallenge, OAuthFailure},
    protocol::{
        content::CallToolResult,
        jsonrpc::{JSON_RPC_ERROR_CODES, McpFailure},
        types::{
            ListResourceTemplatesResult, ListResourcesResult, LoggingLevel, McpProtocolMode,
            ReadResourceResult, Resource, ResourceTemplate, Root, STATELESS_PROTOCOL_VERSION,
            SubscriptionFilter, Tool as McpTool,
        },
    },
    transports::{
        stdio::{StdioTransport, StdioTransportOptions},
        streamable_http::{
            McpHttpErrorKind, StreamableHttpTransport, StreamableHttpTransportOptions,
        },
        transport::McpTransport,
    },
};
use serde_json::{Map, Value};

use super::{
    config::{
        McpServerEntry, config_auth_provider, config_is_http, config_protocol, config_timeout,
    },
    log::McpServerLog,
    oauth::{McpAuthProviderParams, McpOAuthCredentialStore, create_pi_mcp_auth_provider},
    resources::McpResourceServer,
    tools::McpToolCaller,
};
use crate::{
    core::{
        resolve_config_value_or_throw, resolve_headers_or_throw,
        session_environment::SessionEnvironment,
    },
    utils::text::trim_js,
};

pub const DEFAULT_TIMEOUT_SECONDS: f64 = 60.0;
const STDERR_TAIL_CHARS: usize = 2_000;
pub const CONNECT_RETRY_DELAYS_MS: [u64; 2] = [250, 1_000];
const LISTEN_RETRY_DELAYS_MS: [u64; 3] = [1_000, 5_000, 30_000];
const RESTART_CONNECT_TIMEOUT_MS: u64 = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerState {
    Connecting,
    Connected,
    Disconnected,
    NeedsAuth,
    Failed,
    Closed,
}

impl ServerState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Connecting => "connecting",
            Self::Connected => "connected",
            Self::Disconnected => "disconnected",
            Self::NeedsAuth => "needs-auth",
            Self::Failed => "failed",
            Self::Closed => "closed",
        }
    }
}

pub struct CreatedTransport {
    pub transport: Arc<dyn McpTransport>,
    pub stdio: Option<StdioTransport>,
}

impl CreatedTransport {
    pub fn new(transport: Arc<dyn McpTransport>) -> Self {
        Self {
            transport,
            stdio: None,
        }
    }
}

pub type McpTransportFactory = Arc<
    dyn Fn(
            McpServerEntry,
            PathBuf,
            Option<Arc<dyn AuthProvider>>,
        ) -> BoxFuture<'static, Result<CreatedTransport, String>>
        + Send
        + Sync,
>;

pub type ProviderToken = Arc<dyn Fn(String) -> BoxFuture<'static, Option<String>> + Send + Sync>;

fn error_message(error: &McpFailure) -> String {
    error.message()
}

fn is_transient_error(error: &McpFailure) -> bool {
    match error {
        McpFailure::Http(error) => {
            error.status == 408
                || error.status == 429
                || (error.status >= 500 && error.status != 501)
        }
        McpFailure::Network(_) => true,
        _ => false,
    }
}

fn sign_in_required_message(entry: &McpServerEntry) -> String {
    let provider = config_auth_provider(&entry.config);
    match provider {
        Some(provider) => format!(
            "MCP server \"{}\" requires sign-in. Run /login {provider} to sign in.",
            entry.name
        ),
        None => format!(
            "MCP server \"{}\" requires sign-in. Run /mcp to sign in.",
            entry.name
        ),
    }
}

fn uses_oauth(entry: &McpServerEntry) -> bool {
    let crate::core::mcp_servers::McpServerConfig::Http(config) = &entry.config else {
        return false;
    };
    if config_auth_provider(&entry.config).is_some() {
        return false;
    }
    !config
        .headers
        .iter()
        .flatten()
        .any(|(header, _)| header.eq_ignore_ascii_case("authorization"))
}

fn expand_home(value: &str, home: &Path) -> String {
    if value == "~" {
        return home.to_string_lossy().into_owned();
    }
    if value.starts_with("~/") || (cfg!(windows) && value.starts_with("~\\")) {
        let rest = value[2..].trim_start_matches(|c| c == '/' || (cfg!(windows) && c == '\\'));
        return home.join(rest).to_string_lossy().into_owned();
    }
    value.to_owned()
}

fn normalize_lexically(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                let can_pop = matches!(result.components().next_back(), Some(Component::Normal(_)));
                if can_pop {
                    result.pop();
                } else if !matches!(
                    result.components().next_back(),
                    Some(Component::RootDir | Component::Prefix(_))
                ) {
                    result.push("..");
                }
            }
            other => result.push(other.as_os_str()),
        }
    }
    if result.as_os_str().is_empty() {
        result.push(".");
    }
    result
}

pub(crate) fn environment_fetch(
    configured: &Option<pixy_mcp::auth_provider::SharedFetch>,
    environment: &SessionEnvironment,
) -> Option<pixy_mcp::auth_provider::SharedFetch> {
    use pixy_mcp::auth_provider::{FailingMcpFetch, ReqwestMcpFetch};

    if configured.is_some() {
        return configured.clone();
    }
    let fetch: pixy_mcp::auth_provider::SharedFetch = match environment
        .http_config()
        .map_err(|error| error.message)
        .and_then(|config| ReqwestMcpFetch::with_config(&config).map_err(|error| error.message()))
    {
        Ok(fetch) => Arc::new(fetch),
        Err(message) => Arc::new(FailingMcpFetch(message)),
    };
    Some(fetch)
}

pub fn create_default_transport(environment: SessionEnvironment) -> McpTransportFactory {
    Arc::new(move |entry, cwd, auth_provider| {
        let environment = environment.clone();
        async move {
            tokio::task::spawn_blocking(move || {
                use crate::core::mcp_servers::McpServerConfig;
                let name = &entry.name;
                match &entry.config {
                    McpServerConfig::Http(config) => {
                        let headers = match &config.headers {
                            Some(headers) => resolve_headers_or_throw(
                                headers,
                                &format!("MCP server \"{name}\""),
                                &environment,
                            )?,
                            None => None,
                        };
                        let url =
                            url::Url::parse(&config.url).map_err(|error| error.to_string())?;
                        let transport =
                            StreamableHttpTransport::new(StreamableHttpTransportOptions {
                                headers,
                                auth_provider,
                                fetch: environment_fetch(&None, &environment),
                                ..StreamableHttpTransportOptions::new(url)
                            })
                            .map_err(|error| error.message())?;
                        Ok(CreatedTransport::new(Arc::new(transport)))
                    }
                    McpServerConfig::Stdio(config) => {
                        let home = environment.home_dir().to_owned();
                        let mut env = indexmap::IndexMap::new();
                        env.extend(environment.env_vars());
                        for (key, value) in config.env.iter().flatten() {
                            env.insert(
                                key.clone(),
                                resolve_config_value_or_throw(
                                    value,
                                    &format!("MCP server \"{name}\" env \"{key}\""),
                                    &environment,
                                )?,
                            );
                        }
                        let directory = expand_home(config.cwd.as_deref().unwrap_or("."), &home);
                        let transport = StdioTransport::new(StdioTransportOptions {
                            command: expand_home(&config.command, &home),
                            args: config.args.as_ref().map(|args| {
                                args.iter().map(|arg| expand_home(arg, &home)).collect()
                            }),
                            cwd: Some(
                                normalize_lexically(&cwd.join(directory))
                                    .to_string_lossy()
                                    .into_owned(),
                            ),
                            env: Some(env),
                            inherit_env: Some(false),
                            ..StdioTransportOptions::default()
                        });
                        Ok(CreatedTransport {
                            transport: Arc::new(transport.clone()),
                            stdio: Some(transport),
                        })
                    }
                }
            })
            .await
            .map_err(|error| error.to_string())?
        }
        .boxed()
    })
}

fn tail(text: &str, max_units: usize) -> String {
    crate::core::tools::truncate::slice_tail(text, max_units)
}

#[derive(Clone)]
enum ConnAuth {
    Oauth(Arc<McpAuthProvider>),
    Provider(Arc<ProviderTokenAuth>),
}

impl ConnAuth {
    fn as_provider(&self) -> Arc<dyn AuthProvider> {
        match self {
            Self::Oauth(provider) => provider.clone(),
            Self::Provider(provider) => provider.clone(),
        }
    }
}

struct ProviderTokenAuth {
    provider: String,
    token: Option<ProviderToken>,
}

impl AuthProvider for ProviderTokenAuth {
    fn token(&self) -> BoxFuture<'_, Option<String>> {
        async move {
            match &self.token {
                Some(token) => token(self.provider.clone()).await,
                None => None,
            }
        }
        .boxed()
    }
}

type OpenFuture = Shared<BoxFuture<'static, Result<Arc<McpClient>, McpFailure>>>;

struct ConnState {
    state: ServerState,
    error: Option<String>,
    tools: Vec<McpTool>,
    has_resources: bool,
    instructions: Option<String>,
    challenge: Option<OAuthChallenge>,
    client: Option<Arc<McpClient>>,
    opening: Option<OpenFuture>,
    stderr_tail: Option<String>,
}

pub type ConnectionCallback = Arc<dyn Fn(&McpServerConnection) + Send + Sync>;

pub struct McpServerConnectionOptions {
    pub entry: McpServerEntry,
    pub cwd: PathBuf,
    pub create_transport: McpTransportFactory,
    pub credentials: Arc<McpOAuthCredentialStore>,
    pub provider_token: Option<ProviderToken>,
    pub on_tools: ConnectionCallback,
    pub on_change: Option<ConnectionCallback>,
    pub log: Option<Arc<McpServerLog>>,
    pub environment: SessionEnvironment,
    pub fetch: Option<pixy_mcp::auth_provider::SharedFetch>,
}

struct ConnInner {
    entry: McpServerEntry,
    cwd: PathBuf,
    create_transport: McpTransportFactory,
    auth: Option<ConnAuth>,
    on_tools: ConnectionCallback,
    on_change: Option<ConnectionCallback>,
    log: Option<Arc<McpServerLog>>,
    environment: SessionEnvironment,
    shutdown: AbortController,
    state: Mutex<ConnState>,
}

#[derive(Clone)]
pub struct McpServerConnection {
    inner: Arc<ConnInner>,
}

impl McpServerConnection {
    pub fn new(options: McpServerConnectionOptions) -> Self {
        let entry = options.entry;
        let url = if uses_oauth(&entry) {
            match &entry.config {
                crate::core::mcp_servers::McpServerConfig::Http(config) => Some(config.url.clone()),
                crate::core::mcp_servers::McpServerConfig::Stdio(_) => None,
            }
        } else {
            None
        };
        let provider = config_auth_provider(&entry.config);
        let inner = Arc::new_cyclic(|weak: &std::sync::Weak<ConnInner>| {
            let auth = match (&url, provider) {
                (Some(url), _) => {
                    let settings_weak = weak.clone();
                    let challenge_weak = weak.clone();
                    Some(ConnAuth::Oauth(create_pi_mcp_auth_provider(
                        McpAuthProviderParams {
                            server_url: url.clone(),
                            store: options.credentials.for_server(&entry.name, url),
                            settings: Arc::new(move || {
                                let inner = settings_weak
                                    .upgrade()
                                    .ok_or_else(|| McpFailure::other("MCP connection is gone"))?;
                                oauth_settings_of(&inner)
                            }),
                            on_challenge: Arc::new(move |challenge| {
                                if let Some(inner) = challenge_weak.upgrade() {
                                    inner.state.lock().challenge = Some(challenge);
                                }
                            }),
                            app_name: options.environment.app_config().app_name().to_owned(),
                            fetch: environment_fetch(&options.fetch, &options.environment),
                        },
                    )))
                }
                (None, Some(provider)) => Some(ConnAuth::Provider(Arc::new(ProviderTokenAuth {
                    provider,
                    token: options.provider_token.clone(),
                }))),
                (None, None) => None,
            };
            ConnInner {
                entry: entry.clone(),
                cwd: options.cwd.clone(),
                create_transport: options.create_transport.clone(),
                auth,
                on_tools: options.on_tools.clone(),
                on_change: options.on_change.clone(),
                log: options.log.clone(),
                environment: options.environment.clone(),
                shutdown: AbortController::new(),
                state: Mutex::new(ConnState {
                    state: ServerState::Connecting,
                    error: None,
                    tools: Vec::new(),
                    has_resources: false,
                    instructions: None,
                    challenge: None,
                    client: None,
                    opening: None,
                    stderr_tail: None,
                }),
            }
        });
        Self { inner }
    }

    pub fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    pub fn entry(&self) -> &McpServerEntry {
        &self.inner.entry
    }

    pub fn name(&self) -> &str {
        &self.inner.entry.name
    }

    pub fn state(&self) -> ServerState {
        self.inner.state.lock().state
    }

    pub fn error(&self) -> Option<String> {
        self.inner.state.lock().error.clone()
    }

    pub fn tools(&self) -> Vec<McpTool> {
        self.inner.state.lock().tools.clone()
    }

    pub fn has_resources(&self) -> bool {
        self.inner.state.lock().has_resources
    }

    pub fn instructions(&self) -> Option<String> {
        self.inner.state.lock().instructions.clone()
    }

    pub fn challenge(&self) -> Option<OAuthChallenge> {
        self.inner.state.lock().challenge.clone()
    }

    pub fn clear_challenge(&self) {
        self.inner.state.lock().challenge = None;
    }

    pub fn timeout_ms(&self) -> u64 {
        timeout_ms_of(&self.inner.entry)
    }

    pub fn oauth_url(&self) -> Option<String> {
        oauth_url_of(&self.inner.entry)
    }

    pub fn oauth_settings(&self) -> Result<McpOAuthSettings, McpFailure> {
        oauth_settings_of(&self.inner)
    }

    fn closed(&self) -> bool {
        self.inner.shutdown.signal().is_aborted()
    }

    fn changed(&self) {
        if let Some(on_change) = &self.inner.on_change {
            on_change(self);
        }
    }

    fn set_state(&self, state: ServerState, error: Option<String>) {
        let mut guard = self.inner.state.lock();
        guard.state = state;
        guard.error = error;
    }

    pub async fn get_client(&self) -> Result<Arc<McpClient>, McpFailure> {
        if self.closed() {
            return Err(McpFailure::other(format!(
                "MCP server \"{}\" is shut down",
                self.inner.entry.name
            )));
        }
        let opening = {
            let mut state = self.inner.state.lock();
            if let Some(client) = state.client.as_ref().filter(|client| {
                client.connection_state() == pixy_mcp::client::ClientState::Connected
            }) {
                return Ok(client.clone());
            }
            if let Some(opening) = &state.opening {
                opening.clone()
            } else {
                let connection = self.clone();
                let task = tokio::spawn(async move {
                    let result = connection.open().await;
                    connection.inner.state.lock().opening = None;
                    result
                });
                let opening: OpenFuture = async move {
                    task.await
                        .unwrap_or_else(|error| Err(McpFailure::other(error.to_string())))
                }
                .boxed()
                .shared();
                state.opening = Some(opening.clone());
                opening
            }
        };
        opening.await
    }

    pub fn call_tool_with(
        &self,
        name: String,
        args: Map<String, Value>,
        options: McpRequestOptions,
    ) -> BoxFuture<'static, Result<CallToolResult, McpFailure>> {
        let connection = self.clone();
        async move {
            connection
                .with_client(
                    move |client| {
                        let (name, args, options) = (name.clone(), args.clone(), options.clone());
                        async move { client.call_tool(&name, Some(args), &options).await }.boxed()
                    },
                    false,
                )
                .await
        }
        .boxed()
    }

    async fn with_client<T: Send + 'static>(
        &self,
        run: impl Fn(Arc<McpClient>) -> BoxFuture<'static, Result<T, McpFailure>>,
        read_only: bool,
    ) -> Result<T, McpFailure> {
        let mut attempt = 1;
        loop {
            let client = self.get_client().await?;
            match run(client.clone()).await {
                Ok(value) => return Ok(value),
                Err(error) => {
                    if read_only
                        && attempt == 1
                        && matches!(error, McpFailure::Http(_))
                        && is_transient_error(&error)
                    {
                        tokio::time::sleep(Duration::from_millis(CONNECT_RETRY_DELAYS_MS[0])).await;
                        attempt += 1;
                        continue;
                    }
                    if attempt == 1
                        && matches!(&error, McpFailure::Http(http) if http.kind == McpHttpErrorKind::SessionExpired)
                    {
                        let mut state = self.inner.state.lock();
                        if state
                            .client
                            .as_ref()
                            .is_some_and(|current| Arc::ptr_eq(current, &client))
                        {
                            state.client = None;
                        }
                        drop(state);
                        attempt += 1;
                        continue;
                    }
                    if !self.needs_sign_in(&error) {
                        return Err(error);
                    }
                    self.drop_client(&client).await;
                    self.mark_needs_auth();
                    return Err(McpFailure::other(sign_in_required_message(
                        &self.inner.entry,
                    )));
                }
            }
        }
    }

    pub async fn reconnect(&self) -> Result<(), McpFailure> {
        let opening = self.inner.state.lock().opening.clone();
        if let Some(opening) = opening {
            let _ = opening.await;
        }
        let client = self.inner.state.lock().client.clone();
        if let Some(client) = client {
            self.drop_client(&client).await;
        }
        self.get_client().await.map(|_| ())
    }

    pub async fn sign_out(&self) {
        let opening = self.inner.state.lock().opening.clone();
        if let Some(opening) = opening {
            let _ = opening.await;
        }
        let client = self.inner.state.lock().client.clone();
        if let Some(client) = client {
            self.drop_client(&client).await;
        }
        if !self.closed() {
            self.mark_needs_auth();
        }
    }

    fn needs_sign_in(&self, error: &McpFailure) -> bool {
        matches!(
            error,
            McpFailure::OAuth(OAuthFailure::AuthorizationRequired)
        ) || (self.inner.auth.is_some()
            && matches!(error, McpFailure::Http(http) if matches!(http.kind, McpHttpErrorKind::AuthRequired { .. })))
    }

    fn mark_needs_auth(&self) {
        self.set_state(ServerState::NeedsAuth, None);
        self.changed();
    }

    async fn drop_client(&self, client: &Arc<McpClient>) {
        {
            let mut state = self.inner.state.lock();
            if state
                .client
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, client))
            {
                state.client = None;
            }
        }
        client.close().await;
    }

    async fn open(&self) -> Result<Arc<McpClient>, McpFailure> {
        self.set_state(ServerState::Connecting, self.error_keep());
        self.changed();
        let http = config_is_http(&self.inner.entry.config);
        let retries: &[u64] = if http { &CONNECT_RETRY_DELAYS_MS } else { &[] };
        let configured = config_protocol(&self.inner.entry.config).map(str::to_owned);
        let mut protocol = match configured.as_deref() {
            Some(STATELESS_PROTOCOL_VERSION) => McpProtocolMode::Stateless,
            _ => McpProtocolMode::Auto,
        };
        let mut rejected: Option<McpFailure> = None;
        let mut attempt = 0;
        loop {
            self.inner.state.lock().stderr_tail = None;
            let connect_timeout = rejected.is_some().then_some(RESTART_CONNECT_TIMEOUT_MS);
            match self.connect_once(protocol, connect_timeout).await {
                Ok(client) => return Ok(client),
                Err(error) => {
                    let restart = configured.is_none()
                        && rejected.is_none()
                        && !http
                        && matches!(&error, McpFailure::InitializeRejected(rejection) if !matches!(rejection.discover_error, McpFailure::Timeout(_)));
                    if restart && !self.closed() {
                        rejected = Some(error);
                        protocol = McpProtocolMode::Stateless;
                        continue;
                    }
                    let reported = rejected.clone().unwrap_or_else(|| error.clone());
                    let delay = retries.get(attempt).copied();
                    attempt += 1;
                    let Some(delay) =
                        delay.filter(|_| !self.closed() && is_transient_error(&error))
                    else {
                        return Err(self.connect_failed(&reported));
                    };
                    let signal = self.inner.shutdown.signal();
                    tokio::select! {
                        () = tokio::time::sleep(Duration::from_millis(delay)) => {}
                        () = signal.cancelled() => {}
                    }
                    if self.closed() {
                        return Err(self.connect_failed(&reported));
                    }
                }
            }
        }
    }

    fn error_keep(&self) -> Option<String> {
        self.inner.state.lock().error.clone()
    }

    async fn connect_once(
        &self,
        protocol: McpProtocolMode,
        connect_timeout_ms: Option<u64>,
    ) -> Result<Arc<McpClient>, McpFailure> {
        let timeout_ms = self.timeout_ms();
        let mut options =
            McpClientOptions::new("pi", self.inner.environment.app_config().version());
        options.protocol = protocol;
        options.request_timeout_ms = Some(timeout_ms);
        options.connect_timeout_ms = connect_timeout_ms.map(|value| value.min(timeout_ms));
        let cwd = &self.inner.cwd;
        options.roots = Some(McpRoots::Static(vec![Root {
            uri: url::Url::from_file_path(cwd)
                .map(|url| url.to_string())
                .unwrap_or_else(|()| cwd.to_string_lossy().into_owned()),
            name: cwd
                .file_name()
                .map(|name| name.to_string_lossy().into_owned()),
        }]));
        if self.inner.log.is_some() {
            options.log_level = Some(LoggingLevel::Info);
        }
        let client = Arc::new(McpClient::new(options));
        if let Some(log) = self.inner.log.clone() {
            let name = self.inner.entry.name.clone();
            let _ = client.on_notification(
                "notifications/message",
                Arc::new(move |params| log.write(&name, params.as_ref())),
            );
        }
        let closing = Arc::new(tokio::sync::OnceCell::<()>::new());
        let close_once = {
            let client = client.clone();
            move || {
                let client = client.clone();
                let closing = closing.clone();
                async move {
                    closing
                        .get_or_init(|| async move { client.close().await })
                        .await;
                }
            }
        };
        let dispose = self.inner.shutdown.signal().on_abort({
            let close_once = close_once.clone();
            move |_| {
                tokio::spawn(close_once());
            }
        });
        if self.closed() {
            tokio::spawn(close_once());
        }
        let mut stdio: Option<StdioTransport> = None;
        let result = async {
            if self.closed() {
                return Err(McpFailure::other("shut down while connecting"));
            }
            let created = (self.inner.create_transport)(
                self.inner.entry.clone(),
                self.inner.cwd.clone(),
                self.inner.auth.as_ref().map(ConnAuth::as_provider),
            )
            .await
            .map_err(McpFailure::other)?;
            if self.closed() {
                return Err(McpFailure::other("shut down while connecting"));
            }
            stdio = created.stdio.clone();
            client.connect(created.transport).await?;
            let refresh_client = Arc::downgrade(&client);
            let refresh_connection = self.clone();
            let _ = client.on_notification(
                "notifications/tools/list_changed",
                Arc::new(move |_| {
                    let Some(client) = refresh_client.upgrade() else {
                        return;
                    };
                    let connection = refresh_connection.clone();
                    tokio::spawn(async move { connection.refresh_tools(&client).await });
                }),
            );
            let close_connection = self.clone();
            let close_client = Arc::downgrade(&client);
            let close_stdio = stdio.clone();
            let _ = client.on_close(Arc::new(move || {
                if let Some(client) = close_client.upgrade() {
                    close_connection.handle_client_close(&client, close_stdio.as_ref());
                }
            }));
            let capabilities = client.server_capabilities();
            let tools = if capabilities
                .as_ref()
                .is_some_and(|caps| caps.tools.is_some())
            {
                client.list_tools(&McpRequestOptions::default()).await?
            } else {
                Vec::new()
            };
            if self.closed() {
                return Err(McpFailure::other("shut down while connecting"));
            }
            if client.connection_state() != pixy_mcp::client::ClientState::Connected {
                return Err(McpFailure::other("connection closed during setup"));
            }
            {
                let mut state = self.inner.state.lock();
                state.client = Some(client.clone());
                state.tools = tools;
                state.has_resources = capabilities
                    .as_ref()
                    .is_some_and(|caps| caps.resources.is_some());
                state.instructions = client
                    .instructions()
                    .map(|text| trim_js(&text).to_owned())
                    .filter(|text| !text.is_empty());
                state.state = ServerState::Connected;
                state.error = None;
            }
            (self.inner.on_tools)(self);
            self.changed();
            let list_changed = capabilities
                .as_ref()
                .and_then(|caps| caps.tools.as_ref())
                .and_then(|tools| tools.list_changed)
                .unwrap_or(false);
            if client.protocol_version().as_deref() == Some(STATELESS_PROTOCOL_VERSION)
                && list_changed
            {
                let (connection, client) = (self.clone(), client.clone());
                tokio::spawn(async move { connection.watch_tool_changes(client).await });
            }
            Ok(client.clone())
        }
        .await;
        let outcome = match result {
            Ok(client) => Ok(client),
            Err(error) => {
                close_once().await;
                if let Some(stdio) = &stdio {
                    let stderr = tail(trim_js(&stdio.stderr()), STDERR_TAIL_CHARS);
                    self.inner.state.lock().stderr_tail = (!stderr.is_empty()).then_some(stderr);
                }
                Err(error)
            }
        };
        dispose();
        outcome
    }

    fn connect_failed(&self, error: &McpFailure) -> McpFailure {
        if self.needs_sign_in(error) && !self.closed() {
            self.mark_needs_auth();
            return McpFailure::other(sign_in_required_message(&self.inner.entry));
        }
        let message = {
            let mut state = self.inner.state.lock();
            state.state = if self.closed() {
                ServerState::Closed
            } else {
                ServerState::Failed
            };
            let message = match &state.stderr_tail {
                Some(tail) => format!("{}\n{tail}", error_message(error)),
                None => error_message(error),
            };
            state.error = Some(message.clone());
            message
        };
        self.changed();
        McpFailure::other(format!(
            "MCP server \"{}\" failed to connect: {message}",
            self.inner.entry.name
        ))
    }

    fn handle_client_close(&self, client: &Arc<McpClient>, stdio: Option<&StdioTransport>) {
        {
            let mut state = self.inner.state.lock();
            if self.closed()
                || !state
                    .client
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, client))
            {
                return;
            }
            state.client = None;
            state.state = ServerState::Disconnected;
            let stderr = stdio.map(|stdio| tail(trim_js(&stdio.stderr()), STDERR_TAIL_CHARS));
            state.error = Some(match stderr.filter(|stderr| !stderr.is_empty()) {
                Some(stderr) => format!("Connection closed\n{stderr}"),
                None => "Connection closed".to_owned(),
            });
        }
        self.changed();
    }

    fn is_current(&self, client: &Arc<McpClient>) -> bool {
        !self.closed()
            && client.connection_state() == pixy_mcp::client::ClientState::Connected
            && self
                .inner
                .state
                .lock()
                .client
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, client))
    }

    async fn watch_tool_changes(&self, client: Arc<McpClient>) {
        let last_delay = LISTEN_RETRY_DELAYS_MS[LISTEN_RETRY_DELAYS_MS.len() - 1];
        let mut ends = 0usize;
        let mut opened = 0usize;
        while self.is_current(&client) {
            let opened_at = Instant::now();
            let filter = SubscriptionFilter {
                tools_list_changed: Some(true),
                ..SubscriptionFilter::default()
            };
            let listen = client
                .listen(
                    &filter,
                    &McpListenOptions {
                        signal: Some(self.inner.shutdown.signal()),
                    },
                )
                .await;
            if let Ok(subscription) = listen {
                if subscription.notifications.tools_list_changed != Some(true) {
                    subscription.close();
                    return;
                }
                if opened > 0 {
                    let (connection, client) = (self.clone(), client.clone());
                    tokio::spawn(async move { connection.refresh_tools(&client).await });
                }
                let _ = subscription.closed().await;
            }
            ends = if opened_at.elapsed() > Duration::from_millis(last_delay) {
                1
            } else {
                ends + 1
            };
            opened += 1;
            let Some(delay) = LISTEN_RETRY_DELAYS_MS.get(ends - 1).copied() else {
                return;
            };
            if !self.is_current(&client) {
                return;
            }
            let signal = self.inner.shutdown.signal();
            tokio::select! {
                () = tokio::time::sleep(Duration::from_millis(delay)) => {}
                () = signal.cancelled() => {}
            }
        }
    }

    async fn refresh_tools(&self, client: &Arc<McpClient>) {
        match client.list_tools(&McpRequestOptions::default()).await {
            Ok(tools) => {
                let current = {
                    let mut state = self.inner.state.lock();
                    let current = !self.closed()
                        && state
                            .client
                            .as_ref()
                            .is_some_and(|current| Arc::ptr_eq(current, client));
                    if current {
                        state.tools = tools;
                    }
                    current
                };
                if !current {
                    return;
                }
                (self.inner.on_tools)(self);
            }
            Err(error) => {
                self.inner.state.lock().error = Some(format!(
                    "Failed to refresh tools: {}",
                    error_message(&error)
                ));
            }
        }
        self.changed();
    }

    pub async fn close(&self) {
        self.inner.shutdown.abort();
        self.set_state(ServerState::Closed, self.error_keep());
        self.changed();
        let (client, opening) = {
            let mut state = self.inner.state.lock();
            (state.client.take(), state.opening.clone())
        };
        let close_client = async {
            if let Some(client) = client {
                client.close().await;
            }
        };
        let wait_opening = async {
            if let Some(opening) = opening {
                let _ = opening.await;
            }
        };
        futures::future::join(close_client, wait_opening).await;
        if let Some(ConnAuth::Oauth(provider)) = &self.inner.auth {
            provider.settled().await;
        }
    }
}

fn timeout_ms_of(entry: &McpServerEntry) -> u64 {
    let seconds = config_timeout(&entry.config).unwrap_or(DEFAULT_TIMEOUT_SECONDS);
    (seconds * 1000.0) as u64
}

fn oauth_url_of(entry: &McpServerEntry) -> Option<String> {
    if !uses_oauth(entry) {
        return None;
    }
    match &entry.config {
        crate::core::mcp_servers::McpServerConfig::Http(config) => Some(config.url.clone()),
        crate::core::mcp_servers::McpServerConfig::Stdio(_) => None,
    }
}

fn oauth_settings_of(inner: &ConnInner) -> Result<McpOAuthSettings, McpFailure> {
    let crate::core::mcp_servers::McpServerConfig::Http(config) = &inner.entry.config else {
        return Ok(McpOAuthSettings::default());
    };
    let Some(oauth) = &config.oauth else {
        return Ok(McpOAuthSettings::default());
    };
    let client_secret = match &oauth.client_secret {
        Some(secret) => Some(
            resolve_config_value_or_throw(
                secret,
                &format!("MCP server \"{}\" oauth.clientSecret", inner.entry.name),
                &inner.environment,
            )
            .map_err(McpFailure::other)?,
        ),
        None => None,
    };
    let registration = match oauth.client_registration.as_deref() {
        Some("auto") => Some(pixy_mcp::oauth::ClientRegistration::Auto),
        Some("dcr") => Some(pixy_mcp::oauth::ClientRegistration::Dcr),
        Some("cimd") => Some(pixy_mcp::oauth::ClientRegistration::Cimd),
        _ => None,
    };
    Ok(McpOAuthSettings {
        client_id: oauth.client_id.clone(),
        client_secret,
        callback_port: oauth
            .callback_port
            .as_ref()
            .and_then(|port| port.as_u64())
            .and_then(|port| u16::try_from(port).ok()),
        callback_url: oauth.callback_url.clone(),
        scope: oauth.scope.clone(),
        client_name: oauth.client_name.clone(),
        client_registration: registration,
        auth_server_metadata_url: oauth
            .auth_server_metadata_url
            .as_deref()
            .and_then(|url| url::Url::parse(url).ok()),
    })
}

fn without_templates<T: Send + 'static>(
    result: Result<T, McpFailure>,
    empty: T,
) -> Result<T, McpFailure> {
    match result {
        Err(McpFailure::Rpc(error)) if error.code == JSON_RPC_ERROR_CODES.method_not_found => {
            Ok(empty)
        }
        other => other,
    }
}

impl McpToolCaller for McpServerConnection {
    fn call_tool(
        &self,
        name: String,
        args: Map<String, Value>,
        options: McpRequestOptions,
    ) -> BoxFuture<'static, Result<CallToolResult, McpFailure>> {
        self.call_tool_with(name, args, options)
    }
}

impl McpResourceServer for McpServerConnection {
    fn name(&self) -> String {
        self.inner.entry.name.clone()
    }

    fn timeout_ms(&self) -> u64 {
        McpServerConnection::timeout_ms(self)
    }

    fn resources_page(
        &self,
        cursor: Option<String>,
        options: McpRequestOptions,
    ) -> BoxFuture<'static, Result<ListResourcesResult, McpFailure>> {
        let connection = self.clone();
        async move {
            connection
                .with_client(
                    move |client| {
                        let (cursor, options) = (cursor.clone(), options.clone());
                        async move {
                            client
                                .list_resources_page(cursor.as_deref(), &options)
                                .await
                        }
                        .boxed()
                    },
                    true,
                )
                .await
        }
        .boxed()
    }

    fn resource_templates_page(
        &self,
        cursor: Option<String>,
        options: McpRequestOptions,
    ) -> BoxFuture<'static, Result<ListResourceTemplatesResult, McpFailure>> {
        let connection = self.clone();
        async move {
            connection
                .with_client(
                    move |client| {
                        let (cursor, options) = (cursor.clone(), options.clone());
                        async move {
                            without_templates(
                                client
                                    .list_resource_templates_page(cursor.as_deref(), &options)
                                    .await,
                                ListResourceTemplatesResult {
                                    resource_templates: Vec::new(),
                                    next_cursor: None,
                                    meta: None,
                                },
                            )
                        }
                        .boxed()
                    },
                    true,
                )
                .await
        }
        .boxed()
    }

    fn all_resources(
        &self,
        options: McpRequestOptions,
    ) -> BoxFuture<'static, Result<Vec<Resource>, McpFailure>> {
        let connection = self.clone();
        async move {
            connection
                .with_client(
                    move |client| {
                        let options = options.clone();
                        async move { client.list_resources(&options).await }.boxed()
                    },
                    true,
                )
                .await
        }
        .boxed()
    }

    fn all_resource_templates(
        &self,
        options: McpRequestOptions,
    ) -> BoxFuture<'static, Result<Vec<ResourceTemplate>, McpFailure>> {
        let connection = self.clone();
        async move {
            connection
                .with_client(
                    move |client| {
                        let options = options.clone();
                        async move {
                            without_templates(
                                client.list_resource_templates(&options).await,
                                Vec::new(),
                            )
                        }
                        .boxed()
                    },
                    true,
                )
                .await
        }
        .boxed()
    }

    fn read_resource(
        &self,
        uri: String,
        options: McpRequestOptions,
    ) -> BoxFuture<'static, Result<ReadResourceResult, McpFailure>> {
        let connection = self.clone();
        async move {
            connection
                .with_client(
                    move |client| {
                        let (uri, options) = (uri.clone(), options.clone());
                        async move { client.read_resource(&uri, &options).await }.boxed()
                    },
                    true,
                )
                .await
        }
        .boxed()
    }
}
