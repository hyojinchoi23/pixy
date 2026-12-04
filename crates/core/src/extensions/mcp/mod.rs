pub mod cli;
pub mod config;
pub mod log;
pub mod oauth;
pub mod resources;
pub mod runtime;
pub mod tools;
pub mod ui;

mod manager;
mod servers_section;

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
};

use futures::{
    FutureExt,
    future::{BoxFuture, Shared},
};
use parking_lot::Mutex;
use pixy_mcp::{
    abort::{AbortController, AbortSignal},
    naming::{create_mcp_tool_name, mcp_namespace},
};
use serde_json::Value;

pub use self::servers_section::{
    MAX_SERVERS_SECTION_CHARS, MCP_SERVERS_SECTION, McpServerListing, render_servers_section,
};
use self::{
    config::{
        LoadMcpConfigOptions, LoadedMcpConfig, McpExposure, McpScope, McpServerConfigPatch,
        McpServerEntry, config_description, config_enabled, get_mcp_tool_exposure, load_mcp_config,
        patched_config, update_mcp_server_config,
    },
    log::McpServerLog,
    oauth::McpOAuthCredentialStore,
    resources::{McpResourceServer, McpResourceToolOptions, create_mcp_resource_tool_definitions},
    runtime::{McpServerConnection, McpTransportFactory, ProviderToken, create_default_transport},
    tools::{McpToolDefinitionOptions, create_mcp_tool_definition, default_saver},
    ui::McpManagerHost,
};
use crate::{
    core::{
        auth_storage::AuthStorageContext,
        extensions::{
            ExtensionAPI, ExtensionContext, NotificationLevel, ToolDefinition, ToolExposure,
            ToolNamespace,
        },
        mcp_servers::{
            LIST_MCP_RESOURCE_TEMPLATES_TOOL, LIST_MCP_RESOURCES_TOOL, READ_MCP_RESOURCE_TOOL,
            mcp_config_exposure, mcp_config_tool_exposure, validate_mcp_server_config,
        },
        session_environment::SessionEnvironment,
    },
    utils::{open_browser::open_browser, platform::HostPlatform},
};

pub type McpLoadConfig = Arc<dyn Fn(&ExtensionContext) -> LoadedMcpConfig + Send + Sync>;
pub type McpOpenUrl = Arc<dyn Fn(&str) + Send + Sync>;
pub type McpUpdateConfig =
    Arc<dyn Fn(&McpServerEntry, &McpServerConfigPatch) -> Result<(), String> + Send + Sync>;

#[derive(Clone, Default)]
pub struct McpExtensionOptions {
    pub load_config: Option<McpLoadConfig>,
    pub create_transport: Option<McpTransportFactory>,
    pub credentials: Option<Arc<McpOAuthCredentialStore>>,
    pub log_path: Option<PathBuf>,
    pub open_url: Option<McpOpenUrl>,
    pub update_config: Option<McpUpdateConfig>,
    pub startup_wait_ms: Option<u64>,
    pub manager: Option<Arc<dyn McpManagerHost>>,
    pub fetch: Option<pixy_mcp::auth_provider::SharedFetch>,
}

pub(crate) const DEFAULT_STARTUP_WAIT_MS: u64 = 10_000;

const RESOURCE_TOOL_NAMES: [&str; 3] = [
    LIST_MCP_RESOURCES_TOOL,
    LIST_MCP_RESOURCE_TEMPLATES_TOOL,
    READ_MCP_RESOURCE_TOOL,
];

pub(crate) type SharedUnit = Shared<BoxFuture<'static, ()>>;

#[derive(Clone)]
pub(crate) struct Ready {
    pub id: u64,
    pub future: SharedUnit,
}

pub(crate) struct ServerFields {
    pub entry: McpServerEntry,
    pub connection: Option<McpServerConnection>,
    pub registered_config: Option<String>,
    pub message: Option<String>,
    pub attempt: u64,
    pub ready: Option<Ready>,
    pub closing: Option<Ready>,
}

pub(crate) struct McpServer {
    pub name: String,
    pub fields: Mutex<ServerFields>,
}

impl McpServer {
    pub(crate) fn new(entry: McpServerEntry, registered_config: Option<String>) -> Arc<Self> {
        Arc::new(Self {
            name: entry.name.clone(),
            fields: Mutex::new(ServerFields {
                entry,
                connection: None,
                registered_config,
                message: None,
                attempt: 0,
                ready: None,
                closing: None,
            }),
        })
    }

    pub(crate) fn entry(&self) -> McpServerEntry {
        self.fields.lock().entry.clone()
    }

    pub(crate) fn connection(&self) -> Option<McpServerConnection> {
        self.fields.lock().connection.clone()
    }

    pub(crate) fn is_enabled(&self) -> bool {
        config_enabled(&self.fields.lock().entry.config) != Some(false)
    }
}

pub(crate) fn exposure_of(entry: &McpServerEntry) -> McpExposure {
    mcp_config_exposure(&entry.config).unwrap_or(McpExposure::Codemode)
}

pub(crate) fn configured_exposures(entry: &McpServerEntry) -> HashSet<McpExposure> {
    let mut exposures = HashSet::from([exposure_of(entry)]);
    exposures.extend(
        mcp_config_tool_exposure(&entry.config)
            .into_iter()
            .map(|(_, exposure)| exposure),
    );
    exposures
}

pub(crate) fn has_direct_tools(entry: &McpServerEntry) -> bool {
    configured_exposures(entry).contains(&McpExposure::Direct)
}

pub(crate) fn has_indirect_tools(entry: &McpServerEntry) -> bool {
    let exposures = configured_exposures(entry);
    exposures.contains(&McpExposure::Codemode) || exposures.contains(&McpExposure::Deferred)
}

pub(crate) struct ExtState {
    pub servers: Vec<Arc<McpServer>>,
    pub configured_entries: Vec<McpServerEntry>,
    pub config_errors: Vec<String>,
    pub project_config: Option<PathBuf>,
    pub overridden: Vec<String>,
    pub auto_enable_codemode: bool,
    pub warned_unreachable: bool,
    pub pending: Option<SharedUnit>,
    pub waited_for_startup: bool,
    pub session_cwd: PathBuf,
    pub environment: Option<SessionEnvironment>,
    pub model_ctx: Option<ExtensionContext>,
    pub credentials: Option<Arc<McpOAuthCredentialStore>>,
    pub server_log: Option<Arc<McpServerLog>>,
    pub session: AbortController,
    pub tokens_at_sign_in: Vec<(McpServerConnection, String)>,
    pub tool_owners: HashMap<String, String>,
    pub server_tools: HashMap<String, HashSet<String>>,
    pub definitions: HashMap<String, Arc<ToolDefinition>>,
    pub resource_tools_exposure: Option<McpExposure>,
    pub next_id: u64,
}

pub(crate) type Listener = Arc<dyn Fn() + Send + Sync>;

pub(crate) struct Ext {
    pub extension_api: ExtensionAPI,
    pub options: McpExtensionOptions,
    pub state: Mutex<ExtState>,
    pub listeners: Mutex<Vec<(u64, Listener)>>,
    pub background: Mutex<Vec<(u64, SharedUnit)>>,
}

pub(crate) fn notify(ctx: &ExtensionContext, message: &str, level: NotificationLevel) {
    if let Ok(ui) = ctx.ui() {
        ui.notify(message, Some(level));
    }
}

impl Ext {
    pub(crate) fn next_id(&self) -> u64 {
        let mut state = self.state.lock();
        state.next_id += 1;
        state.next_id
    }

    pub(crate) fn session_signal(&self) -> AbortSignal {
        self.state.lock().session.signal()
    }

    pub(crate) fn emit_change(&self) {
        let listeners: Vec<Listener> = self
            .listeners
            .lock()
            .iter()
            .map(|(_, listener)| listener.clone())
            .collect();
        for listener in listeners {
            listener();
        }
    }

    pub(crate) fn subscribe(self: &Arc<Self>, listener: Listener) -> ui::Unsubscribe {
        let id = self.next_id();
        self.listeners.lock().push((id, listener));
        let ext = self.clone();
        Box::new(move || {
            ext.listeners.lock().retain(|(entry, _)| *entry != id);
        })
    }

    pub(crate) fn track<T: Send + 'static>(
        self: &Arc<Self>,
        work: impl std::future::Future<Output = T> + Send + 'static,
    ) -> impl std::future::Future<Output = T> + Send + 'static {
        let id = self.next_id();
        let (done, finished) = tokio::sync::oneshot::channel::<()>();
        let tracked: SharedUnit = async move {
            let _ = finished.await;
        }
        .boxed()
        .shared();
        self.background.lock().push((id, tracked));
        let ext = self.clone();
        async move {
            let result = work.await;
            let _ = done.send(());
            ext.background.lock().retain(|(entry, _)| *entry != id);
            result
        }
    }

    pub(crate) fn find_server(&self, name: &str) -> Option<Arc<McpServer>> {
        self.state
            .lock()
            .servers
            .iter()
            .find(|server| server.name == name)
            .cloned()
    }

    pub(crate) fn servers(&self) -> Vec<Arc<McpServer>> {
        self.state.lock().servers.clone()
    }

    pub(crate) fn includes(&self, server: &Arc<McpServer>) -> bool {
        self.state
            .lock()
            .servers
            .iter()
            .any(|candidate| Arc::ptr_eq(candidate, server))
    }

    pub(crate) fn connections(&self) -> Vec<McpServerConnection> {
        self.servers()
            .iter()
            .filter_map(|server| server.connection())
            .collect()
    }

    fn registered_servers(&self) -> (Vec<Arc<McpServer>>, Vec<String>) {
        let configured = self.state.lock().configured_entries.clone();
        let mut registered = Vec::new();
        let mut overridden = Vec::new();
        for server in self.extension_api.get_mcp_servers().unwrap_or_default() {
            let namespace = mcp_namespace(&server.name);
            if let Some(configured) = configured
                .iter()
                .find(|entry| mcp_namespace(&entry.name) == namespace)
            {
                overridden.push(format!(
                    "\"{}\" registered by {} is overridden by \"{}\" in {}",
                    server.name,
                    server.extension_path.display(),
                    configured.name,
                    configured.source
                ));
                continue;
            }
            let registered_config = Value::Object(server.config.clone());
            let Ok(config) = validate_mcp_server_config(&server.name, &registered_config) else {
                continue;
            };
            registered.push(McpServer::new(
                McpServerEntry {
                    name: server.name.clone(),
                    config,
                    source: server.extension_path.to_string_lossy().into_owned(),
                    scope: Some(McpScope::Extension),
                    override_path: None,
                },
                Some(registered_config.to_string()),
            ));
        }
        (registered, overridden)
    }

    fn credentials(&self) -> Result<Arc<McpOAuthCredentialStore>, String> {
        let mut state = self.state.lock();
        if let Some(credentials) = &state.credentials {
            return Ok(credentials.clone());
        }
        let environment = state
            .environment
            .clone()
            .ok_or("MCP session is not started")?;
        let agent_dir =
            crate::config::get_agent_dir(&environment).map_err(|error| error.to_string())?;
        let context = AuthStorageContext::empty().with_paths(
            Some(environment.home_dir().to_owned()),
            Some(environment.cwd().to_owned()),
        );
        let credentials = Arc::new(McpOAuthCredentialStore::file(&agent_dir, &context)?);
        state.credentials = Some(credentials.clone());
        Ok(credentials)
    }

    fn server_log(&self) -> Option<Arc<McpServerLog>> {
        let mut state = self.state.lock();
        if let Some(log) = &state.server_log {
            return Some(log.clone());
        }
        let path = match &self.options.log_path {
            Some(path) => path.clone(),
            None => crate::config::get_agent_dir(state.environment.as_ref()?)
                .ok()?
                .join("mcp.log"),
        };
        let log = Arc::new(McpServerLog::new(path));
        state.server_log = Some(log.clone());
        Some(log)
    }

    fn open_url(&self, url: &str) {
        match &self.options.open_url {
            Some(open) => open(url),
            None => open_browser(HostPlatform::current(), url),
        }
    }

    fn update_config(
        &self,
        entry: &McpServerEntry,
        patch: &McpServerConfigPatch,
    ) -> Result<(), String> {
        match &self.options.update_config {
            Some(update) => update(entry, patch),
            None => update_mcp_server_config(
                std::path::Path::new(entry.override_path.as_deref().unwrap_or(&entry.source)),
                &entry.name,
                patch,
                entry.override_path.is_some(),
            ),
        }
    }

    fn register_tools(self: &Arc<Self>, connection: &McpServerConnection) {
        let server = connection.entry().name.clone();
        let entry = self
            .find_server(&server)
            .map(|found| found.entry())
            .unwrap_or_else(|| connection.entry().clone());
        let description = config_description(&entry.config)
            .map(|text| crate::utils::text::trim_js(text).to_owned())
            .filter(|text| !text.is_empty());
        let namespace = ToolNamespace {
            name: mcp_namespace(&server),
            aliases: vec![server.clone()],
            description,
            instructions: connection.instructions(),
        };
        let tools = connection.tools();
        let previous = self
            .state
            .lock()
            .server_tools
            .get(&server)
            .cloned()
            .unwrap_or_default();
        let mut current: HashSet<String> = HashSet::new();
        let mut unique: Vec<&str> = Vec::new();
        for tool in &tools {
            if !unique.contains(&tool.name.as_str()) {
                unique.push(&tool.name);
            }
        }
        let plain: Vec<String> = unique
            .iter()
            .map(|tool| create_mcp_tool_name(&server, tool, None))
            .collect();
        let mut definitions = Vec::new();
        for tool in &tools {
            let owner = format!("{server}\0{}", tool.name);
            let name = {
                let mut state = self.state.lock();
                let name = {
                    let is_taken = |candidate: &str| {
                        let existing = state.tool_owners.get(candidate);
                        existing.is_some_and(|existing| *existing != owner)
                            || current.contains(candidate)
                            || plain.iter().position(|name| name == candidate)
                                != plain.iter().rposition(|name| name == candidate)
                    };
                    create_mcp_tool_name(&server, &tool.name, Some(&is_taken))
                };
                state.tool_owners.insert(name.clone(), owner);
                name
            };
            current.insert(name.clone());
            let ext = self.clone();
            let client_server = server.clone();
            let client_tool = tool.name.clone();
            let get_client: tools::GetMcpClient = Arc::new(move || {
                let ext = ext.clone();
                let server = client_server.clone();
                let tool = client_tool.clone();
                async move {
                    let Some(current) = ext.find_server(&server).filter(|found| found.is_enabled())
                    else {
                        return Err(format!("MCP server \"{server}\" is disabled."));
                    };
                    let Some(client) = current.connection() else {
                        return Err(format!("MCP server \"{server}\" is still starting."));
                    };
                    let config = current.entry().config;
                    let offered = client.tools().iter().any(|offered| offered.name == tool);
                    if get_mcp_tool_exposure(&config, &tool) == McpExposure::Hidden
                        || (client.state() == runtime::ServerState::Connected && !offered)
                    {
                        return Err(format!(
                            "MCP tool \"{server}/{tool}\" is no longer available."
                        ));
                    }
                    Ok(Arc::new(client) as Arc<dyn tools::McpToolCaller>)
                }
                .boxed()
            });
            let ext = self.clone();
            let readable_server = server.clone();
            let definition = create_mcp_tool_definition(McpToolDefinitionOptions {
                server: server.clone(),
                tool: tool.clone(),
                name: name.clone(),
                exposure: get_mcp_tool_exposure(&entry.config, &tool.name),
                namespace: namespace.clone(),
                timeout_ms: connection.timeout_ms(),
                get_client,
                readable_resources: Arc::new(move || {
                    ext.resource_servers()
                        .iter()
                        .any(|current| current.name() == readable_server)
                }),
            });
            definitions.push(definition);
        }
        for definition in definitions {
            let shared = Arc::new(definition);
            self.state
                .lock()
                .definitions
                .insert(shared.name().to_owned(), shared.clone());
            let _ = self.extension_api.register_tool((*shared).clone());
        }
        self.state
            .lock()
            .server_tools
            .insert(server.clone(), current.clone());
        for name in previous {
            let definition = self.state.lock().definitions.get(&name).cloned();
            if !current.contains(&name)
                && let Some(definition) = definition
            {
                let _ = self.extension_api.register_tool(hidden(&definition));
            }
        }
        self.sync_resource_tools();
    }

    pub(crate) fn hide_tools(self: &Arc<Self>, server: &str) {
        let names = self
            .state
            .lock()
            .server_tools
            .get(server)
            .cloned()
            .unwrap_or_default();
        for name in names {
            let definition = self.state.lock().definitions.get(&name).cloned();
            if let Some(definition) = definition {
                let _ = self.extension_api.register_tool(hidden(&definition));
            }
        }
        self.state
            .lock()
            .server_tools
            .insert(server.to_owned(), HashSet::new());
        self.sync_resource_tools();
    }

    pub(crate) fn servers_with_resources(&self) -> Vec<Arc<McpServer>> {
        self.servers()
            .into_iter()
            .filter(|server| {
                server
                    .connection()
                    .is_some_and(|connection| connection.has_resources())
                    && server.is_enabled()
                    && exposure_of(&server.entry()) != McpExposure::Hidden
            })
            .collect()
    }

    pub(crate) fn resource_servers(&self) -> Vec<Arc<dyn McpResourceServer>> {
        self.servers_with_resources()
            .iter()
            .filter_map(|server| server.connection())
            .map(|connection| Arc::new(connection) as Arc<dyn McpResourceServer>)
            .collect()
    }

    pub(crate) fn sync_resource_tools(self: &Arc<Self>) {
        let exposures: HashSet<McpExposure> = self
            .servers_with_resources()
            .iter()
            .map(|server| exposure_of(&server.entry()))
            .collect();
        let next = [
            McpExposure::Direct,
            McpExposure::Codemode,
            McpExposure::Deferred,
        ]
        .into_iter()
        .find(|candidate| exposures.contains(candidate))
        .unwrap_or(McpExposure::Hidden);
        let previous = self.state.lock().resource_tools_exposure;
        if previous == Some(next) || (previous.is_none() && next == McpExposure::Hidden) {
            return;
        }
        let Some(environment) = self.state.lock().environment.clone() else {
            return;
        };
        let was_direct = previous == Some(McpExposure::Direct);
        self.state.lock().resource_tools_exposure = Some(next);
        let ext = self.clone();
        let definitions = create_mcp_resource_tool_definitions(McpResourceToolOptions {
            exposure: next,
            servers: Arc::new(move || ext.resource_servers()),
            save_output: default_saver(&environment),
        });
        let names: HashSet<String> = definitions
            .iter()
            .map(|definition| definition.name().to_owned())
            .collect();
        for definition in definitions {
            let _ = self.extension_api.register_tool(definition);
        }
        if was_direct && let Ok(active) = self.extension_api.get_active_tools() {
            let _ = self.extension_api.set_active_tools(
                active
                    .into_iter()
                    .filter(|name| !names.contains(name))
                    .collect(),
            );
        }
    }
}

pub(crate) fn hidden(definition: &Arc<ToolDefinition>) -> ToolDefinition {
    let mut hidden = (**definition).clone();
    hidden.options.exposure = ToolExposure::Hidden;
    hidden
}

pub(crate) fn first_line(text: &str) -> &str {
    text.split('\n').next().unwrap_or("")
}

pub(crate) fn provider_token_for(ctx: ExtensionContext) -> ProviderToken {
    Arc::new(move |provider: String| {
        let access = ctx.with_model_registry(|registry| registry.one_shot_access(&provider));
        async move { access.ok()?.api_key().await }.boxed()
    })
}

pub(crate) fn transport_for(ext: &Ext, environment: &SessionEnvironment) -> McpTransportFactory {
    ext.options
        .create_transport
        .clone()
        .unwrap_or_else(|| create_default_transport(environment.clone()))
}

pub(crate) fn default_load_config(ctx: &ExtensionContext) -> LoadedMcpConfig {
    let environment = ctx.environment().ok();
    let agent_dir = environment
        .as_ref()
        .and_then(|environment| crate::config::get_agent_dir(environment).ok())
        .unwrap_or_default();
    load_mcp_config(&LoadMcpConfigOptions {
        agent_dir,
        cwd: ctx.cwd().unwrap_or_default(),
        project_trusted: ctx.is_project_trusted().unwrap_or(false),
        config_dir_name: environment
            .as_ref()
            .map(|environment| environment.app_config().config_dir_name().to_owned())
            .unwrap_or_default(),
    })
}

pub(crate) fn resource_tool_names() -> HashSet<&'static str> {
    RESOURCE_TOOL_NAMES.into_iter().collect()
}

pub(crate) fn patched_entry(
    entry: &McpServerEntry,
    patch: &McpServerConfigPatch,
) -> McpServerEntry {
    McpServerEntry {
        config: patched_config(&entry.config, patch),
        ..entry.clone()
    }
}

pub use manager::create_mcp_extension;
