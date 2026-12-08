use std::{collections::HashSet, path::PathBuf, sync::Arc, time::Duration};

use futures::{FutureExt, future::BoxFuture};
use parking_lot::Mutex;
use pixy_mcp::{
    abort::{AbortController, AbortSignal},
    oauth::OAuthFailure,
    protocol::jsonrpc::McpFailure,
};
use tokio_util::sync::CancellationToken;

use super::{
    DEFAULT_STARTUP_WAIT_MS, Ext, ExtState, McpExtensionOptions, McpServer, Ready, SharedUnit,
    config::{McpExposure, McpScope, McpServerConfigPatch, McpServerEntry, get_mcp_tool_exposure},
    configured_exposures, default_load_config, exposure_of, first_line, has_direct_tools,
    oauth::{McpSignInPrompt, SignInMcpServerOptions, sign_in_mcp_server},
    patched_entry, provider_token_for,
    runtime::{McpServerConnection, McpServerConnectionOptions, ServerState},
    servers_section::{MCP_SERVERS_SECTION, McpServerListing, render_servers_section_with_shell},
    transport_for,
    ui::{McpMenu, McpMenuAction, McpSelectItem, McpUi},
};
use crate::{
    core::extensions::{
        ArgumentCompletions, AutocompleteItem, BeforeAgentStartEvent, BeforeAgentStartEventResult,
        CommandOptions, DialogOptions, ExtensionAPI, ExtensionCommandContext, ExtensionContext,
        ExtensionMode, ExtensionResult, McpServersChangeEvent, NotificationLevel,
        SessionShutdownEvent, SessionStartEvent, ToolCallEvent, ToolReach, TurnStartEvent,
        UiRequest, UiResponse,
    },
    core::{mcp_servers::mcp_resource_tool, settings_schema::ToolMode},
    extensions::{codemode::tool::CODEMODE_TOOL_NAME, tool_search::tool::TOOL_SEARCH_TOOL_NAME},
};

const MCP_USAGE: &str =
    "Usage: /mcp, /mcp login [server], /mcp logout [server], /mcp reconnect [server]";

enum SignInFailure {
    Cancelled,
    Other(String),
}

impl SignInFailure {
    fn message(self) -> String {
        match self {
            Self::Cancelled => "Sign-in cancelled.".to_owned(),
            Self::Other(message) => message,
        }
    }
}

fn exposure_description(exposure: McpExposure) -> &'static str {
    match exposure {
        McpExposure::Codemode => "called from codemode scripts, which find them with searchTools()",
        McpExposure::Deferred => {
            "not declared until tool_search loads them, then called directly; no codemode needed"
        }
        McpExposure::Direct => "declared to the model like built-in tools",
        McpExposure::Hidden => "",
    }
}

fn describe_state(server: &McpServer, with_error: bool) -> String {
    if !server.is_enabled() {
        return "disabled".to_owned();
    }
    let Some(connection) = server.connection() else {
        return "starting".to_owned();
    };
    match connection.state() {
        ServerState::NeedsAuth => "needs sign-in".to_owned(),
        ServerState::Failed => {
            if with_error {
                format!(
                    "failed: {}",
                    first_line(
                        &connection
                            .error()
                            .unwrap_or_else(|| "unknown error".to_owned())
                    )
                )
            } else {
                "failed".to_owned()
            }
        }
        ServerState::Connected => {
            let count = connection.tools().len();
            format!(
                "connected · {count} tool{}{}",
                if count == 1 { "" } else { "s" },
                if connection.has_resources() {
                    " · resources"
                } else {
                    ""
                }
            )
        }
        ServerState::Connecting => "connecting…".to_owned(),
        other => other.as_str().to_owned(),
    }
}

fn attention_rank(server: &McpServer) -> u8 {
    if !server.is_enabled() {
        return 5;
    }
    match server.connection().map(|connection| connection.state()) {
        Some(ServerState::NeedsAuth) => 0,
        Some(ServerState::Failed) => 1,
        Some(ServerState::Disconnected) => 2,
        Some(ServerState::Connected) => 4,
        _ => 3,
    }
}

fn describe_transport(entry: &McpServerEntry) -> String {
    use crate::core::mcp_servers::McpServerConfig;
    match &entry.config {
        McpServerConfig::Http(config) => config.url.clone(),
        McpServerConfig::Stdio(config) => std::iter::once(config.command.clone())
            .chain(config.args.iter().flatten().cloned())
            .collect::<Vec<_>>()
            .join(" "),
    }
}

fn reaches_server(reach: &ToolReach, server: &str) -> bool {
    match reach {
        ToolReach::All => true,
        ToolReach::Names(words) => {
            let namespace = pixy_mcp::naming::mcp_namespace(server);
            words.iter().any(|word| word.contains(&namespace))
        }
    }
}

pub(crate) fn token_from_signal(signal: &AbortSignal) -> CancellationToken {
    let token = CancellationToken::new();
    let watched = token.clone();
    let signal = signal.clone();
    tokio::spawn(async move {
        tokio::select! {
            () = signal.cancelled() => watched.cancel(),
            () = watched.cancelled() => {}
        }
    });
    token
}

fn cancelled_future(signal: Option<CancellationToken>) -> BoxFuture<'static, ()> {
    match signal {
        Some(signal) => async move { signal.cancelled().await }.boxed(),
        None => futures::future::pending().boxed(),
    }
}

impl Ext {
    fn command_shell_listing_servers(&self, ctx: &ExtensionContext) -> Option<String> {
        use crate::core::{
            settings_manager::effective_bash_settings,
            tools::{bash::bash_commands_enabled, is_command_shell_tool},
        };

        let settings = ctx.settings().unwrap_or_default();
        if ToolMode::from_settings(&settings) != ToolMode::Shell
            || !bash_commands_enabled(&effective_bash_settings(&settings))
        {
            return None;
        }
        let tools = self.extension_api.get_all_tools().ok()?;
        self.extension_api
            .get_active_tools()
            .ok()?
            .into_iter()
            .find(|name| {
                is_command_shell_tool(name)
                    && tools.iter().any(|tool| {
                        tool.definition.name() == name
                            && tool.definition.options.reaches_tools.is_some()
                    })
            })
    }

    fn ensure_discovery_active(self: &Arc<Self>, ctx: &ExtensionContext) {
        let settings = ctx.settings().unwrap_or_default();
        if ToolMode::from_settings(&settings) == ToolMode::Shell {
            return;
        }
        let mut exposures: HashSet<McpExposure> = HashSet::new();
        for server in self.servers() {
            if server.is_enabled() {
                exposures.extend(configured_exposures(&server.entry()));
            }
        }
        let needs_codemode = exposures.contains(&McpExposure::Codemode);
        let needs_tool_search = exposures.contains(&McpExposure::Deferred);
        if !needs_codemode && !needs_tool_search {
            return;
        }
        let tools = self.extension_api.get_all_tools().unwrap_or_default();
        let has_reaching_tool = |name: &str| {
            tools.iter().any(|tool| {
                tool.definition.name() == name && tool.definition.options.reaches_tools.is_some()
            })
        };
        let has_codemode = has_reaching_tool(CODEMODE_TOOL_NAME);
        let has_tool_search = has_reaching_tool(TOOL_SEARCH_TOOL_NAME);
        let active = self.extension_api.get_active_tools().unwrap_or_default();
        if active
            .iter()
            .any(|name| crate::core::tools::is_command_shell_tool(name) && has_reaching_tool(name))
            && crate::core::tools::bash::bash_commands_enabled(
                &crate::core::settings_manager::effective_bash_settings(&settings),
            )
        {
            return;
        }
        let auto = self.state.lock().auto_enable_codemode;
        let mut activate: Vec<String> = Vec::new();
        if needs_codemode
            && has_codemode
            && auto
            && !active.iter().any(|name| name == CODEMODE_TOOL_NAME)
        {
            activate.push(CODEMODE_TOOL_NAME.to_owned());
        }
        if needs_tool_search
            && has_tool_search
            && !active.iter().any(|name| name == TOOL_SEARCH_TOOL_NAME)
        {
            activate.push(TOOL_SEARCH_TOOL_NAME.to_owned());
        }
        if !activate.is_empty() {
            let mut next = active.clone();
            next.extend(activate.iter().cloned());
            let _ = self.extension_api.set_active_tools(next);
        }
        let reachable: Vec<&String> = active.iter().chain(activate.iter()).collect();
        if has_codemode && reachable.iter().any(|name| *name == CODEMODE_TOOL_NAME) {
            return;
        }
        if has_tool_search && reachable.iter().any(|name| *name == TOOL_SEARCH_TOOL_NAME) {
            return;
        }
        {
            let mut state = self.state.lock();
            if state.warned_unreachable {
                return;
            }
            state.warned_unreachable = true;
        }
        let reason = if needs_codemode && has_codemode && !auto {
            " (autoEnableCodemode is false)"
        } else {
            ""
        };
        super::notify(
            ctx,
            &format!(
                "MCP tools are only reachable from the codemode or tool_search tool, but neither is active{reason}; they cannot be called."
            ),
            NotificationLevel::Warning,
        );
    }

    fn stored_tokens(&self, connection: &McpServerConnection) -> String {
        let credentials = self.state.lock().credentials.clone();
        match (connection.oauth_url(), credentials) {
            (Some(url), Some(credentials)) => {
                serde_json::to_string(&credentials.tokens(connection.name(), &url))
                    .unwrap_or_else(|_| "null".to_owned())
            }
            _ => "null".to_owned(),
        }
    }

    fn on_connection_change(&self, connection: &McpServerConnection) {
        if connection.state() != ServerState::NeedsAuth {
            self.state
                .lock()
                .tokens_at_sign_in
                .retain(|(known, _)| !known.same(connection));
        } else {
            let known = self
                .state
                .lock()
                .tokens_at_sign_in
                .iter()
                .any(|(known, _)| known.same(connection));
            if !known {
                let tokens = self.stored_tokens(connection);
                self.state
                    .lock()
                    .tokens_at_sign_in
                    .push((connection.clone(), tokens));
            }
        }
        self.emit_change();
    }

    async fn reconnect_signed_in(self: &Arc<Self>, ctx: &ExtensionContext) {
        let waiting = self.state.lock().tokens_at_sign_in.clone();
        let signed_in: Vec<McpServerConnection> = waiting
            .into_iter()
            .filter(|(connection, tokens)| self.stored_tokens(connection) != *tokens)
            .map(|(connection, _)| connection)
            .collect();
        if signed_in.is_empty() {
            return;
        }
        self.state
            .lock()
            .tokens_at_sign_in
            .retain(|(known, _)| !signed_in.iter().any(|connection| known.same(connection)));
        futures::future::join_all(signed_in.iter().map(|connection| connection.reconnect())).await;
        self.ensure_discovery_active(ctx);
    }

    fn create_connection(
        self: &Arc<Self>,
        server: &Arc<McpServer>,
        is_current: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Option<McpServerConnection> {
        let (environment, cwd, model_ctx) = {
            let state = self.state.lock();
            (
                state.environment.clone()?,
                state.session_cwd.clone(),
                state.model_ctx.clone(),
            )
        };
        let credentials = self.credentials().ok()?;
        let tools_ext = self.clone();
        let tools_current = is_current.clone();
        let change_ext = self.clone();
        let connection = McpServerConnection::new(McpServerConnectionOptions {
            entry: server.entry(),
            cwd,
            create_transport: transport_for(self, &environment),
            credentials,
            provider_token: model_ctx.map(provider_token_for),
            log: self.server_log(),
            environment,
            fetch: self.options.fetch.clone(),
            on_tools: Arc::new(move |connection| {
                if tools_current() {
                    tools_ext.register_tools(connection);
                }
            }),
            on_change: Some(Arc::new(move |connection| {
                if is_current() {
                    change_ext.on_connection_change(connection);
                } else {
                    change_ext
                        .state
                        .lock()
                        .tokens_at_sign_in
                        .retain(|(known, _)| !known.same(connection));
                }
            })),
        });
        server.fields.lock().connection = Some(connection.clone());
        self.emit_change();
        Some(connection)
    }

    pub(crate) fn start_connection(
        self: &Arc<Self>,
        server: &Arc<McpServer>,
        after: Option<SharedUnit>,
    ) -> Ready {
        let signal = self.session_signal();
        let attempt = self.next_id();
        server.fields.lock().attempt = attempt;
        let is_current: Arc<dyn Fn() -> bool + Send + Sync> = {
            let ext = self.clone();
            let server = server.clone();
            Arc::new(move || {
                !signal.is_aborted()
                    && server.fields.lock().attempt == attempt
                    && server.is_enabled()
                    && ext.includes(&server)
            })
        };
        let ext = self.clone();
        let task_server = server.clone();
        let task = tokio::spawn(async move {
            if let Some(after) = after {
                after.await;
            }
            if !is_current() {
                return;
            }
            let Some(connection) = ext.create_connection(&task_server, is_current.clone()) else {
                return;
            };
            if !is_current() {
                return;
            }
            let _ = connection.get_client().await;
        });
        let ready = Ready {
            id: self.next_id(),
            future: async move {
                let _ = task.await;
            }
            .boxed()
            .shared(),
        };
        server.fields.lock().ready = Some(ready.clone());
        ready
    }

    async fn wait_for_servers(
        self: &Arc<Self>,
        waiting: Vec<Arc<McpServer>>,
        signal: Option<CancellationToken>,
    ) {
        loop {
            let ready: Vec<(Arc<McpServer>, Ready)> = waiting
                .iter()
                .filter(|server| server.is_enabled() && self.includes(server))
                .filter_map(|server| {
                    server
                        .fields
                        .lock()
                        .ready
                        .clone()
                        .map(|ready| (server.clone(), ready))
                })
                .collect();
            if ready.is_empty() || signal.as_ref().is_some_and(CancellationToken::is_cancelled) {
                return;
            }
            tokio::select! {
                _ = futures::future::join_all(ready.iter().map(|(_, ready)| ready.future.clone())) => {}
                () = cancelled_future(signal.clone()) => {}
            }
            if signal.as_ref().is_some_and(CancellationToken::is_cancelled)
                || ready.iter().all(|(server, ready)| {
                    !server.is_enabled()
                        || !self.includes(server)
                        || server
                            .fields
                            .lock()
                            .ready
                            .as_ref()
                            .map(|current| current.id)
                            == Some(ready.id)
                })
            {
                return;
            }
        }
    }

    fn report_problems(&self, ctx: &ExtensionContext, only: Option<&[Arc<McpServer>]>) {
        let mut lines: Vec<String> = if only.is_some() {
            Vec::new()
        } else {
            self.state
                .lock()
                .config_errors
                .iter()
                .map(|error| format!("config: {error}"))
                .collect()
        };
        let servers = match only {
            Some(only) => only.to_vec(),
            None => self.servers(),
        };
        for server in servers {
            let state = server.connection().map(|connection| connection.state());
            if matches!(state, Some(ServerState::NeedsAuth | ServerState::Failed)) {
                lines.push(format!(
                    "{}: {}",
                    server.name,
                    describe_state(&server, true)
                ));
            }
        }
        if lines.is_empty() {
            return;
        }
        let body = lines
            .iter()
            .map(|line| format!("  {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        super::notify(
            ctx,
            &format!("MCP servers need attention:\n{body}\nRun /mcp to fix."),
            NotificationLevel::Warning,
        );
    }

    fn save_config(
        &self,
        server: &Arc<McpServer>,
        patch: &McpServerConfigPatch,
        in_project: bool,
    ) -> Option<String> {
        let entry = server.entry();
        let override_path = if in_project {
            self.state
                .lock()
                .project_config
                .clone()
                .map(|path| path.to_string_lossy().into_owned())
        } else {
            entry.override_path.clone()
        };
        let entry = McpServerEntry {
            override_path: override_path.or(entry.override_path.filter(|_| false)),
            ..entry
        };
        if entry.scope != Some(McpScope::Extension)
            && let Err(error) = self.update_config(&entry, patch)
        {
            return Some(format!(
                "Could not update {}: {error}",
                entry.override_path.as_deref().unwrap_or(&entry.source)
            ));
        }
        server.fields.lock().entry = patched_entry(&entry, patch);
        None
    }

    async fn sign_in(
        self: &Arc<Self>,
        server: &Arc<McpServer>,
        prompt: Arc<dyn McpSignInPrompt>,
        cancel: Option<AbortSignal>,
    ) -> Option<SignInFailure> {
        let connection = server.connection();
        let url = connection.as_ref().and_then(McpServerConnection::oauth_url);
        let (Some(connection), Some(url)) = (connection, url) else {
            return Some(SignInFailure::Other(format!(
                "MCP server \"{}\" does not use OAuth.",
                server.name
            )));
        };
        let session_signal = self.session_signal();
        let signal = match cancel {
            Some(cancel) => AbortSignal::any(&[session_signal, cancel]),
            None => session_signal,
        };
        let credentials = match self.credentials() {
            Ok(credentials) => credentials,
            Err(error) => return Some(SignInFailure::Other(format!("Sign-in failed: {error}"))),
        };
        let settings = match connection.oauth_settings() {
            Ok(settings) => settings,
            Err(error) => {
                return Some(SignInFailure::Other(format!(
                    "Sign-in failed: {}",
                    error.message()
                )));
            }
        };
        let work = sign_in_mcp_server(SignInMcpServerOptions {
            server_url: url.clone(),
            store: credentials.for_server(&server.name, &url),
            settings,
            challenge: connection.challenge(),
            prompt,
            signal: Some(signal),
            fetch: match self.state.lock().environment.as_ref() {
                Some(environment) => {
                    super::runtime::environment_fetch(&self.options.fetch, environment)
                }
                None => self.options.fetch.clone(),
            },
        });
        if let Err(error) = self.track(work).await {
            if matches!(error, McpFailure::OAuth(OAuthFailure::SignInCancelled)) {
                return Some(SignInFailure::Cancelled);
            }
            return Some(SignInFailure::Other(format!(
                "Sign-in failed: {}",
                error.message()
            )));
        }
        connection.clear_challenge();
        if let Err(error) = connection.reconnect().await {
            return Some(SignInFailure::Other(format!(
                "Signed in, but {}",
                error.message()
            )));
        }
        None
    }

    async fn sign_out(self: &Arc<Self>, server: &Arc<McpServer>) -> bool {
        let connection = server.connection();
        let url = connection.as_ref().and_then(McpServerConnection::oauth_url);
        let (Some(connection), Some(url)) = (connection, url) else {
            return false;
        };
        let Ok(credentials) = self.credentials() else {
            return false;
        };
        let Ok(removed) = credentials.remove(&server.name, &url) else {
            return false;
        };
        connection.sign_out().await;
        removed
    }

    fn reconnect(self: &Arc<Self>, server: &Arc<McpServer>) -> BoxFuture<'static, Option<String>> {
        let Some(connection) = server.connection() else {
            let message = format!("MCP server \"{}\" is disabled.", server.name);
            return async move { Some(message) }.boxed();
        };
        let previous = server.fields.lock().ready.clone();
        let task = tokio::spawn(async move {
            if let Some(previous) = previous {
                previous.future.await;
            }
            connection
                .reconnect()
                .await
                .err()
                .map(|error| error.message())
        });
        let result: futures::future::Shared<BoxFuture<'static, Option<String>>> =
            async move { task.await.unwrap_or_else(|error| Some(error.to_string())) }
                .boxed()
                .shared();
        let waiter = result.clone();
        server.fields.lock().ready = Some(Ready {
            id: self.next_id(),
            future: async move {
                let _ = waiter.await;
            }
            .boxed()
            .shared(),
        });
        result.boxed()
    }

    fn set_enabled(
        self: &Arc<Self>,
        server: &Arc<McpServer>,
        enabled: bool,
        in_project: bool,
    ) -> BoxFuture<'static, Option<String>> {
        if let Some(failed) = self.save_config(
            server,
            &McpServerConfigPatch {
                enabled: Some(enabled),
                exposure: None,
            },
            in_project,
        ) {
            return async move { Some(failed) }.boxed();
        }
        if !enabled {
            let connection = {
                let mut fields = server.fields.lock();
                fields.attempt = 0;
                fields.connection.take()
            };
            if let Some(connection) = connection {
                let ready = server.fields.lock().ready.clone();
                let closing = Ready {
                    id: self.next_id(),
                    future: async move {
                        let wait = async {
                            if let Some(ready) = ready {
                                ready.future.await;
                            }
                        };
                        futures::future::join(connection.close(), wait).await;
                    }
                    .boxed()
                    .shared(),
                };
                server.fields.lock().closing = Some(closing);
            }
            let closing = server.fields.lock().closing.clone();
            self.hide_tools(&server.name);
            self.emit_change();
            let server = server.clone();
            return async move {
                if let Some(closing) = &closing {
                    closing.future.clone().await;
                    let mut fields = server.fields.lock();
                    if fields.closing.as_ref().map(|current| current.id) == Some(closing.id) {
                        fields.closing = None;
                    }
                }
                None
            }
            .boxed();
        }
        let after = server
            .fields
            .lock()
            .closing
            .clone()
            .map(|closing| closing.future);
        let ready = self.start_connection(server, after);
        async move {
            ready.future.await;
            None
        }
        .boxed()
    }

    fn set_exposure(
        self: &Arc<Self>,
        server: &Arc<McpServer>,
        exposure: McpExposure,
    ) -> Option<String> {
        if let Some(failed) = self.save_config(
            server,
            &McpServerConfigPatch {
                enabled: None,
                exposure: Some(exposure),
            },
            false,
        ) {
            return Some(failed);
        }
        if let Some(connection) = server.connection()
            && connection.state() == ServerState::Connected
        {
            self.register_tools(&connection);
        }
        self.sync_resource_tools();
        let indirect: HashSet<String> = self
            .extension_api
            .get_all_tools()
            .unwrap_or_default()
            .iter()
            .filter(|tool| {
                tool.definition.options.exposure != crate::core::extensions::ToolExposure::Direct
            })
            .map(|tool| tool.definition.name().to_owned())
            .collect();
        let tools = self
            .state
            .lock()
            .server_tools
            .get(&server.name)
            .cloned()
            .unwrap_or_default();
        let active = self.extension_api.get_active_tools().unwrap_or_default();
        let _ = self.extension_api.set_active_tools(
            active
                .into_iter()
                .filter(|name| !tools.contains(name) || !indirect.contains(name))
                .collect(),
        );
        self.emit_change();
        None
    }

    fn notices(&self) -> Vec<String> {
        let state = self.state.lock();
        state
            .config_errors
            .iter()
            .map(|error| format!("config: {error}"))
            .chain(
                state
                    .overridden
                    .iter()
                    .map(|line| format!("overridden: {line}")),
            )
            .collect()
    }

    fn agent_dir_text(&self) -> String {
        let environment = self.state.lock().environment.clone();
        environment
            .and_then(|environment| crate::config::get_agent_dir(&environment).ok())
            .map(|dir| dir.join("mcp.json").to_string_lossy().into_owned())
            .unwrap_or_else(|| "mcp.json".to_owned())
    }

    fn config_dir_name(&self) -> String {
        self.state
            .lock()
            .environment
            .as_ref()
            .map(|environment| environment.app_config().config_dir_name().to_owned())
            .unwrap_or_default()
    }

    fn servers_menu(self: &Arc<Self>) -> McpMenu {
        let notices = self.notices().join("\n");
        let mut servers = self.servers();
        servers.sort_by(|a, b| {
            attention_rank(a)
                .cmp(&attention_rank(b))
                .then_with(|| crate::extensions::codemode::tool::locale_compare(&a.name, &b.name))
        });
        McpMenu {
            title: "MCP servers".to_owned(),
            details: None,
            error: (!notices.is_empty()).then_some(notices),
            items: servers
                .iter()
                .map(|server| {
                    let entry = server.entry();
                    let origin = if entry.override_path.is_some() {
                        "global, project override".to_owned()
                    } else {
                        entry
                            .scope
                            .map(|scope| scope.as_str().to_owned())
                            .unwrap_or_else(|| entry.source.clone())
                    };
                    McpSelectItem::new(
                        server.name.clone(),
                        server.name.clone(),
                        Some(format!(
                            "{} · {} · {origin}",
                            describe_state(server, true),
                            exposure_of(&entry).as_str()
                        )),
                    )
                })
                .collect(),
            empty: Some(format!(
                "No MCP servers configured. Add them to {} or {}/mcp.json.",
                self.agent_dir_text(),
                self.config_dir_name()
            )),
            selected: None,
            confirm_label: "manage".to_owned(),
            cancel_label: "close".to_owned(),
        }
    }

    fn server_menu(self: &Arc<Self>, name: &str) -> McpMenu {
        let Some(server) = self.find_server(name) else {
            return McpMenu {
                title: name.to_owned(),
                details: None,
                error: None,
                items: Vec::new(),
                empty: Some("This server is no longer configured.".to_owned()),
                selected: None,
                confirm_label: String::new(),
                cancel_label: "back".to_owned(),
            };
        };
        let entry = server.entry();
        let connection = server.connection();
        let message = server.fields.lock().message.clone();
        let saved = if entry.scope == Some(McpScope::Extension) {
            "for this session".to_owned()
        } else if entry.override_path.is_some() {
            "saved to the project mcp.json".to_owned()
        } else if let Some(scope) = entry.scope {
            format!("saved to the {} mcp.json", scope.as_str())
        } else {
            "saved to mcp.json".to_owned()
        };
        let project_config = self.state.lock().project_config.clone();
        let in_project = entry.scope == Some(McpScope::Global)
            && entry.override_path.is_none()
            && project_config.is_some();
        let in_project_saved = "saved to the project mcp.json".to_owned();
        let mut items: Vec<McpSelectItem> = Vec::new();
        if !server.is_enabled() {
            items.push(
                McpMenuAction::SetEnabled {
                    enabled: true,
                    project: false,
                }
                .item("Enable", Some(saved.clone())),
            );
            if in_project {
                items.push(
                    McpMenuAction::SetEnabled {
                        enabled: true,
                        project: true,
                    }
                    .item("Enable in this project", Some(in_project_saved.clone())),
                );
            }
        } else {
            let state = connection.as_ref().map(McpServerConnection::state);
            if state == Some(ServerState::NeedsAuth) {
                items.push(
                    McpMenuAction::SignIn.item("Sign in", Some("opens the browser".to_owned())),
                );
            }
            if let (Some(ServerState::Connected), Some(connection)) = (state, &connection) {
                items.push(McpMenuAction::Tools.item(
                    "Tools",
                    Some(format!("{} offered", connection.tools().len())),
                ));
            }
            if matches!(
                state,
                Some(
                    ServerState::Failed
                        | ServerState::Disconnected
                        | ServerState::Connected
                        | ServerState::NeedsAuth
                )
            ) {
                items.push(McpMenuAction::Reconnect.item("Reconnect", None));
            }
            if state == Some(ServerState::Connected)
                && connection.as_ref().is_some_and(|c| c.oauth_url().is_some())
            {
                items.push(McpMenuAction::SignOut.item(
                    "Sign out",
                    Some("deletes the stored credentials".to_owned()),
                ));
            }
            items.push(
                McpMenuAction::Exposure
                    .item("Exposure", Some(exposure_of(&entry).as_str().to_owned())),
            );
            items.push(
                McpMenuAction::SetEnabled {
                    enabled: false,
                    project: false,
                }
                .item("Disable", Some(saved.clone())),
            );
            if in_project {
                items.push(
                    McpMenuAction::SetEnabled {
                        enabled: false,
                        project: true,
                    }
                    .item("Disable in this project", Some(in_project_saved.clone())),
                );
            }
        }
        let mut details = vec![
            describe_transport(&entry),
            format!(
                "{}: {}",
                entry.scope.map_or("config", McpScope::as_str),
                entry.source
            ),
        ];
        if let Some(path) = &entry.override_path {
            details.push(format!("project override: {path}"));
        }
        details.push(format!("State: {}", describe_state(&server, false)));
        let connected =
            connection.as_ref().map(McpServerConnection::state) == Some(ServerState::Connected);
        let error: Vec<String> = [
            message,
            if connected {
                None
            } else {
                connection.as_ref().and_then(McpServerConnection::error)
            },
        ]
        .into_iter()
        .flatten()
        .collect();
        let error = error.join("\n");
        McpMenu {
            title: format!("MCP server {name}"),
            details: Some(details.join("\n")),
            error: (!error.is_empty()).then_some(error),
            selected: items.first().map(|item| item.value.clone()),
            items,
            empty: None,
            confirm_label: "select".to_owned(),
            cancel_label: "back".to_owned(),
        }
    }

    async fn show_tools(self: &Arc<Self>, ui: &Arc<dyn McpUi>, server: &Arc<McpServer>) {
        let entry = server.entry();
        let exposure = exposure_of(&entry);
        let overridden =
            !crate::core::mcp_servers::mcp_config_tool_exposure(&entry.config).is_empty();
        let ext = self.clone();
        let server = server.clone();
        ui.menu(
            Arc::new(move || {
                let entry = server.entry();
                let tools = server
                    .connection()
                    .map(|connection| connection.tools())
                    .unwrap_or_default();
                McpMenu {
                    title: format!("Tools of {}", server.name),
                    details: Some(format!(
                        "Exposure {}: {}{}",
                        exposure.as_str(),
                        if exposure == McpExposure::Hidden {
                            "unreachable"
                        } else {
                            exposure_description(exposure)
                        },
                        if overridden {
                            "\nSome tools override it with toolExposure."
                        } else {
                            ""
                        }
                    )),
                    error: None,
                    items: tools
                        .iter()
                        .map(|tool| {
                            let tool_exposure = get_mcp_tool_exposure(&entry.config, &tool.name);
                            let description =
                                first_line(tool.description.as_deref().unwrap_or("")).to_owned();
                            McpSelectItem::new(
                                tool.name.clone(),
                                tool.name.clone(),
                                Some(if tool_exposure == exposure {
                                    description
                                } else {
                                    format!("[{}] {description}", tool_exposure.as_str())
                                }),
                            )
                        })
                        .collect(),
                    empty: Some("The server offers no tools.".to_owned()),
                    selected: None,
                    confirm_label: "back".to_owned(),
                    cancel_label: "back".to_owned(),
                }
            }),
            None,
        )
        .await;
        let _ = ext;
    }

    async fn choose_exposure(
        self: &Arc<Self>,
        ui: &Arc<dyn McpUi>,
        server: &Arc<McpServer>,
    ) -> Option<String> {
        let entry = server.entry();
        let current = exposure_of(&entry);
        let details = if entry.scope == Some(McpScope::Extension) {
            format!(
                "Applies to this session; the server is registered by {}.",
                entry.source
            )
        } else {
            format!(
                "Saved to {}.",
                entry.override_path.as_deref().unwrap_or(&entry.source)
            )
        };
        let name = server.name.clone();
        let choice = ui
            .menu(
                Arc::new(move || McpMenu {
                    title: format!("Exposure of {name}"),
                    details: Some(details.clone()),
                    error: None,
                    items: [
                        McpExposure::Codemode,
                        McpExposure::Deferred,
                        McpExposure::Direct,
                    ]
                    .into_iter()
                    .map(|exposure| {
                        McpSelectItem::new(
                            exposure.as_str(),
                            format!(
                                "{}{}",
                                if exposure == current { "✓ " } else { "  " },
                                exposure.as_str()
                            ),
                            Some(exposure_description(exposure).to_owned()),
                        )
                    })
                    .collect(),
                    empty: None,
                    selected: Some(current.as_str().to_owned()),
                    confirm_label: "save".to_owned(),
                    cancel_label: "back".to_owned(),
                }),
                None,
            )
            .await?;
        let choice = McpExposure::parse(&choice)?;
        if choice == current {
            return None;
        }
        self.set_exposure(server, choice)
    }

    fn sign_in_with_ui(
        self: &Arc<Self>,
        ui: Arc<dyn McpUi>,
        server: Arc<McpServer>,
    ) -> BoxFuture<'static, Option<SignInFailure>> {
        let ext = self.clone();
        async move {
            let title = format!("Sign in to {}", server.name);
            let cancel = AbortController::new();
            let status = {
                let ui = ui.clone();
                let title = title.clone();
                let cancel = cancel.clone();
                move |message: &str| {
                    let cancel = cancel.clone();
                    ui.status(&title, message, Some(Arc::new(move || cancel.abort())));
                }
            };
            status("Contacting the authorization server…");
            struct UiPrompt {
                ext: Arc<Ext>,
                ui: Arc<dyn McpUi>,
                title: String,
                url: Mutex<String>,
                cancel: AbortController,
            }
            impl McpSignInPrompt for UiPrompt {
                fn show_authorization_url(&self, url: &url::Url) {
                    *self.url.lock() = url.to_string();
                    self.ext.open_url(url.as_str());
                }

                fn prompt_for_redirect_url(
                    &self,
                    signal: AbortSignal,
                ) -> BoxFuture<'static, Option<String>> {
                    let url = self.url.lock().clone();
                    let (ui, title, cancel) =
                        (self.ui.clone(), self.title.clone(), self.cancel.clone());
                    async move {
                        let value = ui.redirect_url(&title, &url, signal).await;
                        let cancel = cancel.clone();
                        ui.status(
                            &title,
                            "Connecting…",
                            Some(Arc::new(move || cancel.abort())),
                        );
                        value
                    }
                    .boxed()
                }
            }
            let prompt = Arc::new(UiPrompt {
                ext: ext.clone(),
                ui: ui.clone(),
                title,
                url: Mutex::new(String::new()),
                cancel: cancel.clone(),
            });
            ext.sign_in(&server, prompt, Some(cancel.signal())).await
        }
        .boxed()
    }

    fn run_in_background(
        self: &Arc<Self>,
        ctx: &ExtensionContext,
        server: &Arc<McpServer>,
        operation: BoxFuture<'static, Option<String>>,
    ) {
        let attempt = server.fields.lock().attempt;
        let signal = self.session_signal();
        let ext = self.clone();
        let ctx = ctx.clone();
        let server = server.clone();
        let work = self.track(async move {
            let message = operation.await;
            if signal.is_aborted()
                || server.fields.lock().attempt != attempt
                || !ext.includes(&server)
            {
                return;
            }
            server.fields.lock().message = message;
            ext.ensure_discovery_active(&ctx);
            ext.emit_change();
        });
        tokio::spawn(work);
    }

    async fn run_action(
        self: &Arc<Self>,
        ui: &Arc<dyn McpUi>,
        ctx: &ExtensionContext,
        server: &Arc<McpServer>,
        action: Option<McpMenuAction>,
    ) {
        let signal = self.session_signal();
        let mut message: Option<String> = None;
        match action {
            Some(McpMenuAction::SignIn) => {
                message = self
                    .sign_in_with_ui(ui.clone(), server.clone())
                    .await
                    .map(SignInFailure::message);
            }
            Some(McpMenuAction::Reconnect) => {
                let operation = self.reconnect(server);
                self.run_in_background(
                    ctx,
                    server,
                    async move {
                        let _ = operation.await;
                        None
                    }
                    .boxed(),
                );
            }
            Some(McpMenuAction::SignOut) => {
                self.sign_out(server).await;
            }
            Some(McpMenuAction::Tools) => self.show_tools(ui, server).await,
            Some(McpMenuAction::Exposure) => message = self.choose_exposure(ui, server).await,
            Some(McpMenuAction::SetEnabled { enabled, project }) => {
                let operation = self.set_enabled(server, enabled, project);
                self.run_in_background(ctx, server, operation);
            }
            None => {}
        }
        if signal.is_aborted() {
            return;
        }
        server.fields.lock().message = message;
        self.ensure_discovery_active(ctx);
        self.emit_change();
    }

    pub(crate) async fn manage(self: &Arc<Self>, ui: Arc<dyn McpUi>, ctx: ExtensionContext) {
        let subscribe: super::ui::Subscribe = {
            let ext = self.clone();
            Arc::new(move |listener| ext.subscribe(listener))
        };
        loop {
            let ext = self.clone();
            let Some(name) = ui
                .menu(
                    Arc::new(move || ext.servers_menu()),
                    Some(subscribe.clone()),
                )
                .await
            else {
                return;
            };
            loop {
                let ext = self.clone();
                let menu_name = name.clone();
                let action = ui
                    .menu(
                        Arc::new(move || ext.server_menu(&menu_name)),
                        Some(subscribe.clone()),
                    )
                    .await;
                let server = self.find_server(&name);
                let (Some(action), Some(server)) = (action, server) else {
                    break;
                };
                self.run_action(&ui, &ctx, &server, McpMenuAction::from_id(&action))
                    .await;
            }
        }
    }

    fn format_status(self: &Arc<Self>) -> String {
        let servers = self.servers();
        let (errors, overridden) = {
            let state = self.state.lock();
            (state.config_errors.clone(), state.overridden.clone())
        };
        if servers.is_empty() && errors.is_empty() && overridden.is_empty() {
            return format!(
                "No MCP servers configured. Add them to {} or {}/mcp.json.",
                self.agent_dir_text(),
                self.config_dir_name()
            );
        }
        let mut lines: Vec<String> = servers
            .iter()
            .map(|server| {
                let entry = server.entry();
                let exposure = exposure_of(&entry);
                let connection = server.connection();
                let name = &server.name;
                if connection.as_ref().map(McpServerConnection::state)
                    == Some(ServerState::NeedsAuth)
                {
                    return format!(
                        "{name}: needs sign-in, run /mcp login {name} ({})",
                        exposure.as_str()
                    );
                }
                let tools = match &connection {
                    Some(connection) if connection.state() == ServerState::Connected => {
                        format!(", {} tools", connection.tools().len())
                    }
                    _ => String::new(),
                };
                let state = if !server.is_enabled() {
                    "disabled".to_owned()
                } else {
                    match connection.as_ref().map(McpServerConnection::state) {
                        Some(ServerState::Disconnected) => {
                            "disconnected, reconnects on next call".to_owned()
                        }
                        Some(state) => state.as_str().to_owned(),
                        None => "starting".to_owned(),
                    }
                };
                let error = match &connection {
                    Some(connection) if connection.state() != ServerState::Connected => connection
                        .error()
                        .map(|error| {
                            format!(
                                "\n    {}",
                                error.split('\n').collect::<Vec<_>>().join("\n    ")
                            )
                        })
                        .unwrap_or_default(),
                    _ => String::new(),
                };
                format!("{name}: {state}{tools} ({}){error}", exposure.as_str())
            })
            .collect();
        lines.extend(errors.iter().map(|error| format!("config error: {error}")));
        lines.extend(overridden.iter().map(|line| format!("overridden: {line}")));
        lines.join("\n")
    }

    async fn pick_server(
        self: &Arc<Self>,
        name: Option<&str>,
        ctx: &ExtensionCommandContext,
        eligible: impl Fn(&Arc<McpServer>) -> bool,
        preferred: impl Fn(&Arc<McpServer>) -> bool,
        none: &str,
    ) -> Option<Arc<McpServer>> {
        if let Some(name) = name {
            let server = self.find_server(name);
            match &server {
                None => super::notify(
                    &ctx.session,
                    &format!("No MCP server named \"{name}\"."),
                    NotificationLevel::Error,
                ),
                Some(server) if !eligible(server) => {
                    super::notify(&ctx.session, none, NotificationLevel::Error)
                }
                _ => {}
            }
            return server.filter(|server| eligible(server));
        }
        let candidates: Vec<Arc<McpServer>> = self
            .servers()
            .into_iter()
            .filter(|server| eligible(server))
            .collect();
        if candidates.is_empty() {
            super::notify(&ctx.session, none, NotificationLevel::Info);
            return None;
        }
        let preferred: Vec<&Arc<McpServer>> = candidates
            .iter()
            .filter(|server| preferred(server))
            .collect();
        if candidates.len() == 1 {
            return candidates.first().cloned();
        }
        if preferred.len() == 1 {
            return preferred.first().map(|server| (*server).clone());
        }
        let ui = ctx.session.ui().ok()?;
        let response = ui
            .prompt(UiRequest::Select {
                title: "MCP server".to_owned(),
                options: candidates
                    .iter()
                    .map(|server| server.name.clone())
                    .collect(),
                dialog: DialogOptions::default(),
            })
            .await
            .ok()?;
        let UiResponse::Text(choice) = response else {
            return None;
        };
        candidates.into_iter().find(|server| server.name == choice)
    }

    async fn login_command(
        self: &Arc<Self>,
        server: &Arc<McpServer>,
        ctx: &ExtensionCommandContext,
    ) {
        let name = server.name.clone();
        if !ctx.session.has_ui().unwrap_or(false) {
            super::notify(
                &ctx.session,
                &format!("Signing in to MCP server \"{name}\" requires interactive mode."),
                NotificationLevel::Error,
            );
            return;
        }
        let signal = self.session_signal();
        let failure = match (
            ctx.session.mode().unwrap_or_default(),
            self.options.manager.clone(),
        ) {
            (ExtensionMode::Tui, Some(host)) => {
                let result = Arc::new(Mutex::new(None));
                let (ext, server, slot) = (self.clone(), server.clone(), result.clone());
                let shown = host
                    .show(Box::new(move |ui| {
                        async move {
                            *slot.lock() = Some(ext.sign_in_with_ui(ui, server).await);
                        }
                        .boxed()
                    }))
                    .await;
                if let Err(error) = shown {
                    super::notify(&ctx.session, &error, NotificationLevel::Error);
                }
                let outcome = result.lock().take();
                outcome.flatten()
            }
            _ => {
                struct CtxPrompt {
                    ext: Arc<Ext>,
                    ctx: ExtensionContext,
                    name: String,
                }
                impl McpSignInPrompt for CtxPrompt {
                    fn show_authorization_url(&self, url: &url::Url) {
                        super::notify(
                            &self.ctx,
                            &format!(
                                "Sign in to MCP server \"{}\" in your browser:\n{url}",
                                self.name
                            ),
                            NotificationLevel::Info,
                        );
                        self.ext.open_url(url.as_str());
                    }

                    fn prompt_for_redirect_url(
                        &self,
                        signal: AbortSignal,
                    ) -> BoxFuture<'static, Option<String>> {
                        let (ctx, name) = (self.ctx.clone(), self.name.clone());
                        async move {
                            let ui = ctx.ui().ok()?;
                            let response = ui
                                .prompt(UiRequest::Input {
                                    title: format!("Waiting for sign-in to \"{name}\". If the browser cannot reach this machine, paste the URL it was redirected to."),
                                    placeholder: Some("http://127.0.0.1:.../callback?code=...".to_owned()),
                                    dialog: DialogOptions {
                                        timeout: None,
                                        signal: Some(token_from_signal(&signal)),
                                    },
                                })
                                .await
                                .ok()?;
                            match response {
                                UiResponse::Text(text) => Some(text),
                                _ => None,
                            }
                        }
                        .boxed()
                    }
                }
                let prompt = Arc::new(CtxPrompt {
                    ext: self.clone(),
                    ctx: ctx.session.clone(),
                    name: name.clone(),
                });
                self.sign_in(server, prompt, None).await
            }
        };
        if signal.is_aborted() {
            return;
        }
        if let Some(failure) = failure {
            let level = if matches!(failure, SignInFailure::Cancelled) {
                NotificationLevel::Info
            } else {
                NotificationLevel::Error
            };
            super::notify(&ctx.session, &failure.message(), level);
            return;
        }
        self.ensure_discovery_active(&ctx.session);
        let tools = server
            .connection()
            .map_or(0, |connection| connection.tools().len());
        super::notify(
            &ctx.session,
            &format!("Signed in to MCP server \"{name}\" ({tools} tools)."),
            NotificationLevel::Info,
        );
    }

    fn on_session_start(self: &Arc<Self>, ctx: &ExtensionContext) {
        let loaded = match &self.options.load_config {
            Some(load) => load(ctx),
            None => default_load_config(ctx),
        };
        let Ok(environment) = ctx.environment() else {
            return;
        };
        let session = AbortController::new();
        let signal = session.signal();
        {
            let mut state = self.state.lock();
            state.config_errors = loaded.errors.clone();
            state.project_config = loaded.project_config.clone();
            state.auto_enable_codemode = loaded.auto_enable_codemode.unwrap_or(true);
            state.warned_unreachable = false;
            state.waited_for_startup = false;
            state.session_cwd = ctx.cwd().unwrap_or_default();
            state.environment = Some(environment);
            state.model_ctx = Some(ctx.clone());
            state.session = session;
            state.configured_entries = loaded.servers.clone();
        }
        let (registered, overridden) = self.registered_servers();
        self.state.lock().overridden = overridden;
        let mut servers: Vec<Arc<McpServer>> = loaded
            .servers
            .iter()
            .map(|entry| McpServer::new(entry.clone(), None))
            .collect();
        servers.extend(registered);
        self.state.lock().servers = servers;
        self.emit_change();
        self.ensure_discovery_active(ctx);
        let enabled: Vec<Arc<McpServer>> = self
            .servers()
            .into_iter()
            .filter(|server| server.is_enabled())
            .collect();
        if enabled.is_empty() {
            self.report_problems(ctx, None);
            return;
        }
        let runtime: SharedUnit = async { tokio::task::yield_now().await }.boxed().shared();
        let ready: Vec<Ready> = enabled
            .iter()
            .map(|server| self.start_connection(server, Some(runtime.clone())))
            .collect();
        let ext = self.clone();
        let ctx = ctx.clone();
        let task = tokio::spawn(async move {
            futures::future::join_all(ready.iter().map(|ready| ready.future.clone())).await;
            if !signal.is_aborted() {
                ext.report_problems(&ctx, None);
            }
        });
        self.state.lock().pending = Some(
            async move {
                let _ = task.await;
            }
            .boxed()
            .shared(),
        );
    }

    async fn wait_for_direct_servers(self: &Arc<Self>, ctx: &ExtensionContext) {
        {
            let mut state = self.state.lock();
            if state.waited_for_startup {
                return;
            }
            state.waited_for_startup = true;
        }
        let ready: Vec<SharedUnit> = self
            .servers()
            .iter()
            .filter(|server| server.is_enabled() && has_direct_tools(&server.entry()))
            .filter_map(|server| server.fields.lock().ready.clone().map(|ready| ready.future))
            .collect();
        if ready.is_empty() {
            return;
        }
        let wait = Duration::from_millis(
            self.options
                .startup_wait_ms
                .unwrap_or(DEFAULT_STARTUP_WAIT_MS),
        );
        let finished = tokio::select! {
            _ = futures::future::join_all(ready) => true,
            () = tokio::time::sleep(wait) => false,
        };
        if !finished {
            super::notify(
                ctx,
                "MCP servers are still connecting; their tools become available once connected.",
                NotificationLevel::Info,
            );
        }
    }

    fn argument_completions(self: &Arc<Self>, prefix: &str) -> Option<Vec<AutocompleteItem>> {
        let trimmed = prefix.trim_start();
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        let ends_with_space = trimmed.ends_with(char::is_whitespace);
        let (action, server, rest): (Option<&str>, Option<&str>, usize) =
            match (parts.as_slice(), ends_with_space) {
                ([], _) => (Some(""), None, 0),
                ([action], false) => (Some(action), None, 0),
                ([action], true) => (Some(action), Some(""), 0),
                ([action, server], false) => (Some(action), Some(server), 0),
                ([action, server, ..], _) => (
                    Some(action),
                    Some(server),
                    parts.len() - 2 + usize::from(ends_with_space),
                ),
            };
        if rest > 0 {
            return None;
        }
        let action = action.unwrap_or("");
        let Some(server) = server else {
            return Some(
                ["login", "logout", "reconnect"]
                    .into_iter()
                    .filter(|item| item.starts_with(action))
                    .map(|item| AutocompleteItem {
                        value: format!("{item} "),
                        label: item.to_owned(),
                        description: None,
                    })
                    .collect(),
            );
        };
        if !matches!(action, "login" | "logout" | "reconnect") {
            return None;
        }
        let items: Vec<AutocompleteItem> = self
            .servers()
            .into_iter()
            .filter(|candidate| {
                if action == "reconnect" {
                    candidate.connection().is_some()
                } else {
                    candidate
                        .connection()
                        .is_some_and(|connection| connection.oauth_url().is_some())
                }
            })
            .filter(|candidate| candidate.name.starts_with(server))
            .map(|candidate| AutocompleteItem {
                value: format!("{action} {}", candidate.name),
                label: candidate.name.clone(),
                description: Some(describe_state(&candidate, true)),
            })
            .collect();
        (!items.is_empty()).then_some(items)
    }

    async fn command(
        self: &Arc<Self>,
        args: String,
        ctx: ExtensionCommandContext,
    ) -> ExtensionResult<()> {
        let parts: Vec<&str> = args.split_whitespace().collect();
        let (action, name, extra) = (
            parts.first().copied(),
            parts.get(1).copied(),
            parts.len().saturating_sub(2),
        );
        let Some(action) = action else {
            let host = self.options.manager.clone();
            if ctx.session.mode().unwrap_or_default() == ExtensionMode::Tui
                && let Some(host) = host
            {
                let (ext, session) = (self.clone(), ctx.session.clone());
                host.show(Box::new(move |ui| {
                    async move { ext.manage(ui, session).await }.boxed()
                }))
                .await?;
            } else {
                let pending = self.state.lock().pending.clone();
                if let Some(pending) = pending {
                    pending.await;
                }
                super::notify(&ctx.session, &self.format_status(), NotificationLevel::Info);
            }
            return Ok(());
        };
        if extra > 0 {
            super::notify(&ctx.session, MCP_USAGE, NotificationLevel::Warning);
            return Ok(());
        }
        let pending = self.state.lock().pending.clone();
        if let Some(pending) = pending {
            pending.await;
        }
        let oauth_none = "No enabled MCP server uses OAuth. Only HTTP servers without an Authorization header do.";
        match action {
            "login" => {
                let server = self
                    .pick_server(
                        name,
                        &ctx,
                        |server| server.connection().is_some_and(|c| c.oauth_url().is_some()),
                        |server| {
                            server.connection().map(|c| c.state()) == Some(ServerState::NeedsAuth)
                        },
                        oauth_none,
                    )
                    .await;
                if let Some(server) = server {
                    self.login_command(&server, &ctx).await;
                }
            }
            "logout" => {
                let server = self
                    .pick_server(
                        name,
                        &ctx,
                        |server| server.connection().is_some_and(|c| c.oauth_url().is_some()),
                        |server| {
                            server.connection().map(|c| c.state()) == Some(ServerState::NeedsAuth)
                        },
                        oauth_none,
                    )
                    .await;
                let Some(server) = server else {
                    return Ok(());
                };
                let removed = self.sign_out(&server).await;
                let message = if removed {
                    format!("Signed out of MCP server \"{}\".", server.name)
                } else {
                    format!("No stored credentials for MCP server \"{}\".", server.name)
                };
                super::notify(&ctx.session, &message, NotificationLevel::Info);
            }
            "reconnect" => {
                let server = self
                    .pick_server(
                        name,
                        &ctx,
                        |server| server.connection().is_some(),
                        |server| {
                            matches!(
                                server.connection().map(|c| c.state()),
                                Some(ServerState::Failed | ServerState::Disconnected)
                            )
                        },
                        "No enabled MCP server to reconnect.",
                    )
                    .await;
                let Some(server) = server else {
                    return Ok(());
                };
                match self.reconnect(&server).await {
                    Some(failure) => {
                        super::notify(&ctx.session, &failure, NotificationLevel::Error)
                    }
                    None => {
                        self.ensure_discovery_active(&ctx.session);
                        super::notify(
                            &ctx.session,
                            &format!(
                                "Reconnected to MCP server \"{}\" ({}).",
                                server.name,
                                describe_state(&server, true)
                            ),
                            NotificationLevel::Info,
                        );
                    }
                }
            }
            _ => super::notify(&ctx.session, MCP_USAGE, NotificationLevel::Warning),
        }
        Ok(())
    }

    fn install(self: &Arc<Self>) -> ExtensionResult<()> {
        let ext = self.clone();
        self.extension_api
            .on_sync::<SessionStartEvent>(move |_event, ctx| {
                ext.on_session_start(ctx);
                Ok(None)
            })?;
        let ext = self.clone();
        self.extension_api
            .on::<BeforeAgentStartEvent>(move |event, ctx| {
                let ext = ext.clone();
                let ctx = ctx.clone();
                let options = event.prompt.options.clone();
                Box::pin(async move {
                    ext.wait_for_direct_servers(&ctx).await;
                    let listings: Vec<McpServerListing> = ext
                        .servers()
                        .iter()
                        .map(|server| McpServerListing {
                            entry: server.entry(),
                            instructions: server
                                .connection()
                                .and_then(|connection| connection.instructions()),
                        })
                        .collect();
                    let via_shell = ext.command_shell_listing_servers(&ctx);
                    let mut options = options.write();
                    match render_servers_section_with_shell(&listings, via_shell.as_deref()) {
                        Some(section) => {
                            options
                                .sections
                                .insert(MCP_SERVERS_SECTION.to_owned(), section);
                        }
                        None => {
                            options.sections.shift_remove(MCP_SERVERS_SECTION);
                        }
                    }
                    Ok(None::<BeforeAgentStartEventResult>)
                })
            })?;
        let ext = self.clone();
        self.extension_api.on::<ToolCallEvent>(move |event, ctx| {
            let ext = ext.clone();
            let ctx = ctx.clone();
            let tool_name = event.call.tool_name.clone();
            let input = event.input.clone();
            Box::pin(async move {
                let tools = ext.extension_api.get_all_tools().unwrap_or_default();
                let Some(tool) = tools
                    .iter()
                    .find(|candidate| candidate.definition.name() == tool_name)
                else {
                    return Ok(None);
                };
                let ready_servers: Vec<Arc<McpServer>> = ext
                    .servers()
                    .into_iter()
                    .filter(|server| server.is_enabled() && server.fields.lock().ready.is_some())
                    .collect();
                if ready_servers.is_empty() {
                    return Ok(None);
                }
                let reach = tool
                    .definition
                    .options
                    .reaches_tools
                    .as_ref()
                    .map(|reach| reach(&input));
                let waiting: Vec<Arc<McpServer>> = if let Some(reach) = reach {
                    ready_servers
                        .into_iter()
                        .filter(|server| reaches_server(&reach, &server.name))
                        .collect()
                } else if mcp_resource_tool(&tool_name).is_some() {
                    ready_servers
                } else {
                    let owner = ext
                        .state
                        .lock()
                        .tool_owners
                        .get(&tool_name)
                        .and_then(|owner| owner.split('\0').next().map(str::to_owned));
                    ready_servers
                        .into_iter()
                        .filter(|server| Some(&server.name) == owner.as_ref())
                        .collect()
                };
                ext.wait_for_servers(waiting, ctx.signal().ok().flatten())
                    .await;
                Ok(None)
            })
        })?;
        let ext = self.clone();
        self.extension_api
            .on::<TurnStartEvent>(move |_event, ctx| {
                let ext = ext.clone();
                let ctx = ctx.clone();
                Box::pin(async move {
                    if !ext.state.lock().tokens_at_sign_in.is_empty() {
                        ext.reconnect_signed_in(&ctx).await;
                    }
                    Ok(None)
                })
            })?;
        let ext = self.clone();
        self.extension_api
            .on::<McpServersChangeEvent>(move |_event, ctx| {
                let ext = ext.clone();
                let ctx = ctx.clone();
                Box::pin(async move {
                    ext.servers_changed(&ctx).await;
                    Ok(None)
                })
            })?;
        let ext = self.clone();
        self.extension_api
            .on::<SessionShutdownEvent>(move |_event, _ctx| {
                let ext = ext.clone();
                Box::pin(async move {
                    ext.state.lock().session.abort();
                    let closing = ext.connections();
                    ext.state.lock().servers = Vec::new();
                    ext.emit_change();
                    let background: Vec<SharedUnit> = ext
                        .background
                        .lock()
                        .iter()
                        .map(|(_, work)| work.clone())
                        .collect();
                    futures::future::join(
                        futures::future::join_all(background),
                        futures::future::join_all(closing.iter().map(McpServerConnection::close)),
                    )
                    .await;
                    Ok(None)
                })
            })?;
        let (ext, completions_ext) = (self.clone(), self.clone());
        let handler: crate::core::extensions::CommandHandler = Arc::new(move |(args, ctx)| {
            let ext = ext.clone();
            Box::pin(async move { ext.command(args, ctx).await })
        });
        let completions: ArgumentCompletions = Arc::new(move |prefix: String| {
            let ext = completions_ext.clone();
            Box::pin(async move { ext.argument_completions(&prefix) })
        });
        self.extension_api.register_command(
            "mcp",
            CommandOptions {
                description: Some("Manage MCP servers: sign in, reconnect, enable or disable, and change exposure".to_owned()),
                get_argument_completions: Some(completions),
                handler,
            },
        )
    }

    async fn servers_changed(self: &Arc<Self>, ctx: &ExtensionContext) {
        let signal = self.session_signal();
        if signal.is_aborted() {
            return;
        }
        let (registered, overridden) = self.registered_servers();
        self.state.lock().overridden = overridden;
        let next: Vec<(String, Option<String>)> = registered
            .iter()
            .map(|server| {
                (
                    server.name.clone(),
                    server.fields.lock().registered_config.clone(),
                )
            })
            .collect();
        let removed: Vec<Arc<McpServer>> = self
            .servers()
            .into_iter()
            .filter(|server| {
                let fields = server.fields.lock();
                fields.entry.scope == Some(McpScope::Extension)
                    && next
                        .iter()
                        .find(|(name, _)| *name == server.name)
                        .map(|(_, config)| config)
                        != Some(&fields.registered_config)
            })
            .collect();
        self.state
            .lock()
            .servers
            .retain(|server| !removed.iter().any(|gone| Arc::ptr_eq(gone, server)));
        for server in &removed {
            self.hide_tools(&server.name);
        }
        let added: Vec<Arc<McpServer>> = registered
            .into_iter()
            .filter(|server| self.find_server(&server.name).is_none())
            .collect();
        self.state.lock().servers.extend(added.iter().cloned());
        self.emit_change();
        self.ensure_discovery_active(ctx);
        futures::future::join_all(
            removed
                .iter()
                .filter_map(|server| server.connection())
                .map(|c| async move { c.close().await }),
        )
        .await;
        let connecting: Vec<Arc<McpServer>> = added
            .into_iter()
            .filter(|server| server.is_enabled())
            .collect();
        if signal.is_aborted() || connecting.is_empty() {
            return;
        }
        let ready: Vec<Ready> = connecting
            .iter()
            .map(|server| self.start_connection(server, None))
            .collect();
        futures::future::join_all(ready.iter().map(|ready| ready.future.clone())).await;
        if signal.is_aborted() {
            futures::future::join_all(
                connecting
                    .iter()
                    .filter_map(|server| server.connection())
                    .map(|c| async move { c.close().await }),
            )
            .await;
            return;
        }
        self.report_problems(ctx, Some(&connecting));
    }
}

pub fn create_mcp_extension(
    options: McpExtensionOptions,
) -> impl Fn(ExtensionAPI) -> ExtensionResult<()> + Send + Sync {
    move |extension_api: ExtensionAPI| {
        let session = AbortController::new();
        session.abort();
        let ext = Arc::new(Ext {
            extension_api,
            options: options.clone(),
            state: Mutex::new(ExtState {
                servers: Vec::new(),
                configured_entries: Vec::new(),
                config_errors: Vec::new(),
                project_config: None::<PathBuf>,
                overridden: Vec::new(),
                auto_enable_codemode: true,
                warned_unreachable: false,
                pending: None,
                waited_for_startup: false,
                session_cwd: PathBuf::new(),
                environment: None,
                model_ctx: None,
                credentials: options.credentials.clone(),
                server_log: None,
                session,
                tokens_at_sign_in: Vec::new(),
                tool_owners: Default::default(),
                server_tools: Default::default(),
                definitions: Default::default(),
                resource_tools_exposure: None,
                next_id: 0,
            }),
            listeners: Mutex::new(Vec::new()),
            background: Mutex::new(Vec::new()),
        });
        ext.install()
    }
}
