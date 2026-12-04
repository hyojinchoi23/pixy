use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use futures::{FutureExt, future::BoxFuture};
use pixy_mcp::{
    abort::{AbortController, AbortSignal},
    auth_provider::SharedFetch,
    oauth::OAuthFailure,
    protocol::jsonrpc::McpFailure,
};
use serde_json::{Map, Value, json};

use super::{
    McpOpenUrl,
    config::{
        LoadMcpConfigOptions, LoadedMcpConfig, McpServerEntry, add_mcp_server_config,
        config_auth_provider, config_enabled, get_mcp_tool_exposure, load_mcp_config,
        remove_mcp_server_config,
    },
    log::McpServerLog,
    oauth::{McpOAuthCredentialStore, McpSignInPrompt, SignInMcpServerOptions, sign_in_mcp_server},
    runtime::{
        McpServerConnection, McpServerConnectionOptions, McpTransportFactory, ProviderToken,
        ServerState, create_default_transport,
    },
};
use crate::{
    core::{
        auth_storage::AuthStorageContext,
        mcp_servers::{McpServerConfig, validate_mcp_server_config},
        model_runtime::{CreateModelRuntimeOptions, ModelRuntime, ModelsPath},
        session_environment::SessionEnvironment,
        trust_manager::ProjectTrustStore,
    },
    utils::{
        open_browser::open_browser, platform::HostPlatform, terminal_input::TerminalInput,
        terminal_question::question_terminal,
    },
};

pub type CliLine = Arc<dyn Fn(&str) + Send + Sync>;

const DEFAULT_LOGIN_TIMEOUT_SECONDS: f64 = 300.0;

#[derive(Clone)]
pub struct McpCommandOptions {
    pub environment: SessionEnvironment,
    pub cwd: PathBuf,
    pub agent_dir: PathBuf,
    pub credentials: Option<Arc<McpOAuthCredentialStore>>,
    pub provider_token: Option<ProviderToken>,
    pub open_url: Option<McpOpenUrl>,
    pub log: Option<CliLine>,
    pub error: Option<CliLine>,
    pub create_transport: Option<McpTransportFactory>,
    pub fetch: Option<SharedFetch>,
}

impl McpCommandOptions {
    pub fn new(
        environment: SessionEnvironment,
        cwd: impl Into<PathBuf>,
        agent_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            environment,
            cwd: cwd.into(),
            agent_dir: agent_dir.into(),
            credentials: None,
            provider_token: None,
            open_url: None,
            log: None,
            error: None,
            create_transport: None,
            fetch: None,
        }
    }
}

struct Output {
    log: CliLine,
    error: CliLine,
}

fn app_name(options: &McpCommandOptions) -> String {
    options.environment.app_config().app_name().to_owned()
}

fn config_dir_name(options: &McpCommandOptions) -> String {
    options
        .environment
        .app_config()
        .config_dir_name()
        .to_owned()
}

fn help_text(options: &McpCommandOptions) -> String {
    let app = app_name(options);
    let dir = config_dir_name(options);
    format!(
        "Usage:
  {app} mcp add <server> [options] -- <command> [args...]
  {app} mcp add <server> [options] --url <url>
  {app} mcp remove <server> [-l]
  {app} mcp list [--json]
  {app} mcp login <server> [-l] [--timeout <seconds>]
  {app} mcp logout <server> [-l]

Configure and check MCP servers and sign in to OAuth servers without starting a session.
Reads ~/{dir}/agent/mcp.json and, in trusted projects, {dir}/mcp.json.

Commands:
  add <server>            Add or replace a server in mcp.json
  remove <server>         Remove a server from mcp.json
  list                    Show state, tools, and errors (exits 1 on failure)
  login <server>          Sign in through the browser
  logout <server>         Delete the stored OAuth credentials

Options for add, remove, login, and logout:
  -l, --local             Use {dir}/mcp.json in the current project instead of the global file

Options for add:
  --url <url>             Streamable HTTP server URL (instead of a command)
  --env <KEY=VALUE>       Environment variable for a stdio server (repeatable)
  --cwd <dir>             Working directory for a stdio server
  --header <KEY=VALUE>    HTTP header (repeatable)
  --bearer-token-env-var <NAME>
                          Send \"Authorization: Bearer ${{NAME}}\"
  --oauth-client-id <id>  Pre-registered OAuth client id
  --oauth-client-secret <secret>
                          OAuth client secret (may be ${{NAME}} or !command)
  --oauth-callback-port <port>
                          Fixed OAuth callback port
  --oauth-client-name <name>
                          Client name sent when registering with the OAuth server
  --oauth-client-registration <mode>
                          auto (default) or dcr
  --exposure <mode>       codemode (default), deferred, direct, or hidden
  --description <text>    What the server offers, shown in the system prompt

Other options:
  --json                  Print the list as JSON
  --timeout <seconds>     Time limit for the whole sign-in (default: 300)"
    )
}

fn help_hint(options: &McpCommandOptions) -> String {
    format!("Use \"{} mcp --help\" for usage.", app_name(options))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Flag,
    Value,
    List,
}

#[derive(Default)]
struct ParsedOptions {
    positional: Vec<String>,
    values: HashMap<String, Option<String>>,
    lists: HashMap<String, Vec<String>>,
}

impl ParsedOptions {
    fn has(&self, option: &str) -> bool {
        self.values.contains_key(option) || self.lists.contains_key(option)
    }

    fn value(&self, option: &str) -> Option<String> {
        self.values.get(option).cloned().flatten()
    }
}

fn parse_options(
    args: &[String],
    known: &[(&str, Kind)],
    output: &Output,
    hint: &str,
    max_positionals: usize,
) -> Option<ParsedOptions> {
    let mut parsed = ParsedOptions::default();
    let mut index = 0;
    while index < args.len() {
        let typed = &args[index];
        let arg = if typed == "-l" {
            "--local"
        } else {
            typed.as_str()
        };
        if arg == "--" || parsed.positional.len() >= max_positionals {
            let start = if arg == "--" { index + 1 } else { index };
            parsed.positional.extend(args[start..].iter().cloned());
            break;
        }
        if !arg.starts_with("--") {
            parsed.positional.push(arg.to_owned());
            index += 1;
            continue;
        }
        let name = &arg[2..];
        let Some((_, kind)) = known.iter().find(|(candidate, _)| *candidate == name) else {
            (output.error)(&format!("Unknown option {typed}.\n{hint}"));
            return None;
        };
        if *kind == Kind::Flag {
            parsed.values.insert(name.to_owned(), None);
            index += 1;
            continue;
        }
        index += 1;
        let Some(value) = args.get(index) else {
            (output.error)(&format!("{arg} needs a value."));
            return None;
        };
        if *kind == Kind::List {
            parsed
                .lists
                .entry(name.to_owned())
                .or_default()
                .push(value.clone());
        } else {
            parsed.values.insert(name.to_owned(), Some(value.clone()));
        }
        index += 1;
    }
    Some(parsed)
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<u16> = a.encode_utf16().collect();
    let b: Vec<u16> = b.encode_utf16().collect();
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut current = vec![i];
        for j in 1..=b.len() {
            current.push(
                (previous[j] + 1)
                    .min(current[j - 1] + 1)
                    .min(previous[j - 1] + usize::from(a[i - 1] != b[j - 1])),
            );
        }
        previous = current;
    }
    previous[b.len()]
}

fn parse_pairs(
    option: &str,
    pairs: Option<&Vec<String>>,
    output: &Output,
) -> Option<Map<String, Value>> {
    let mut record = Map::new();
    for pair in pairs.into_iter().flatten() {
        let Some(separator) = pair.find('=').filter(|separator| *separator > 0) else {
            (output.error)(&format!("--{option} expects KEY=VALUE, got \"{pair}\"."));
            return None;
        };
        record.insert(
            pair[..separator].to_owned(),
            Value::String(pair[separator + 1..].to_owned()),
        );
    }
    Some(record)
}

fn describe_transport(entry: &McpServerEntry) -> String {
    match &entry.config {
        McpServerConfig::Http(config) => config.url.clone(),
        McpServerConfig::Stdio(config) => std::iter::once(config.command.clone())
            .chain(config.args.iter().flatten().cloned())
            .collect::<Vec<_>>()
            .join(" "),
    }
}

fn transport_factory(options: &McpCommandOptions) -> McpTransportFactory {
    options
        .create_transport
        .clone()
        .unwrap_or_else(|| create_default_transport(options.environment.clone()))
}

fn credentials_of(options: &McpCommandOptions) -> Result<Arc<McpOAuthCredentialStore>, String> {
    if let Some(credentials) = &options.credentials {
        return Ok(credentials.clone());
    }
    let context = AuthStorageContext::empty().with_paths(
        Some(options.environment.home_dir().to_owned()),
        Some(options.environment.cwd().to_owned()),
    );
    Ok(Arc::new(McpOAuthCredentialStore::file(
        &options.agent_dir,
        &context,
    )?))
}

fn provider_token_reader(options: &McpCommandOptions) -> ProviderToken {
    if let Some(token) = &options.provider_token {
        return token.clone();
    }
    let environment = options.environment.clone();
    let agent_dir = options.agent_dir.clone();
    let runtime: Arc<tokio::sync::OnceCell<Option<Arc<ModelRuntime>>>> = Arc::default();
    Arc::new(move |provider: String| {
        let (environment, agent_dir, runtime) =
            (environment.clone(), agent_dir.clone(), runtime.clone());
        async move {
            let runtime = runtime
                .get_or_init(|| async {
                    ModelRuntime::create(
                        &environment,
                        CreateModelRuntimeOptions {
                            auth_path: Some(agent_dir.join("auth.json")),
                            models_path: ModelsPath::File(agent_dir.join("models.json")),
                            skip_initial_refresh: true,
                            ..CreateModelRuntimeOptions::default()
                        },
                    )
                    .await
                    .ok()
                    .map(Arc::new)
                })
                .await
                .clone()?;
            runtime
                .get_auth(&provider, Default::default())
                .await
                .ok()
                .flatten()?
                .auth
                .api_key
        }
        .boxed()
    })
}

fn create_connection(
    entry: &McpServerEntry,
    options: &McpCommandOptions,
    credentials: &Arc<McpOAuthCredentialStore>,
    provider_token: &ProviderToken,
) -> McpServerConnection {
    McpServerConnection::new(McpServerConnectionOptions {
        entry: entry.clone(),
        cwd: options.cwd.clone(),
        create_transport: transport_factory(options),
        credentials: credentials.clone(),
        provider_token: Some(provider_token.clone()),
        on_tools: Arc::new(|_| {}),
        on_change: None,
        log: Some(Arc::new(McpServerLog::new(
            options.agent_dir.join("mcp.log"),
        ))),
        environment: options.environment.clone(),
        fetch: options.fetch.clone(),
    })
}

pub async fn run_mcp_command(args: Vec<String>, mut options: McpCommandOptions) -> i32 {
    let output = Output {
        log: options
            .log
            .clone()
            .unwrap_or_else(|| Arc::new(|line| println!("{line}"))),
        error: options
            .error
            .clone()
            .unwrap_or_else(|| Arc::new(|line| eprintln!("{line}"))),
    };
    if options.environment.http_proxy_setting().is_none()
        && options.environment.http_idle_timeout_ms().is_none()
    {
        let project_trusted = ProjectTrustStore::new(&options.environment, &options.agent_dir)
            .get(&options.cwd)
            .ok()
            .flatten()
            == Some(true);
        if let Ok(settings) = crate::core::settings_manager::SettingsManager::create(
            &options.environment,
            Some(&options.agent_dir),
            crate::core::settings_manager::SettingsManagerCreateOptions { project_trusted },
        ) {
            match crate::core::sdk::environment_with_http(&options.environment, &settings) {
                Ok(environment) => options.environment = environment,
                Err(error) => {
                    (output.error)(&error.to_string());
                    return 1;
                }
            }
        }
    }
    let app = app_name(&options);
    let hint = help_hint(&options);
    let command = args.first().map(String::as_str);
    let rest: Vec<String> = args.iter().skip(1).cloned().collect();
    let Some(command) = command.filter(|command| {
        *command != "help" && !args.iter().any(|arg| arg == "--help" || arg == "-h")
    }) else {
        (output.log)(&help_text(&options));
        return 0;
    };
    let project_config = options.cwd.join(config_dir_name(&options)).join("mcp.json");
    if command == "add" {
        return add(&rest, &project_config, &options, &output);
    }
    if command == "remove" {
        return remove(&rest, &project_config, &options, &output);
    }
    let project_trusted = ProjectTrustStore::new(&options.environment, &options.agent_dir)
        .get(&options.cwd)
        .ok()
        .flatten()
        == Some(true);
    let loaded = load_mcp_config(&LoadMcpConfigOptions {
        agent_dir: options.agent_dir.clone(),
        cwd: options.cwd.clone(),
        project_trusted,
        config_dir_name: config_dir_name(&options),
    });
    let untrusted_note = (!project_trusted && project_config.exists()).then(|| {
        format!(
            "{} is ignored because the project is not trusted. Start {app} in the project to trust it.",
            project_config.display()
        )
    });
    let credentials = match credentials_of(&options) {
        Ok(credentials) => credentials,
        Err(error) => {
            (output.error)(&error);
            return 1;
        }
    };
    let provider_token = provider_token_reader(&options);
    match command {
        "list" => {
            let Some(parsed) =
                parse_options(&rest, &[("json", Kind::Flag)], &output, &hint, usize::MAX)
            else {
                return 1;
            };
            if !parsed.positional.is_empty() {
                (output.error)(&format!("Usage: {app} mcp list [--json]\n{hint}"));
                return 1;
            }
            list(
                &loaded,
                parsed.has("json"),
                untrusted_note,
                &options,
                &credentials,
                &provider_token,
                &output,
            )
            .await
        }
        "login" | "logout" => {
            let known: &[(&str, Kind)] = if command == "login" {
                &[("local", Kind::Flag), ("timeout", Kind::Value)]
            } else {
                &[("local", Kind::Flag)]
            };
            let Some(parsed) = parse_options(&rest, known, &output, &hint, usize::MAX) else {
                return 1;
            };
            let name = parsed.positional.first();
            let (Some(name), true) = (name, parsed.positional.len() <= 1) else {
                (output.error)(&format!("Usage: {app} mcp {command} <server> [-l]\n{hint}"));
                return 1;
            };
            let Some(entry) = loaded.servers.iter().find(|server| server.name == *name) else {
                let names: Vec<&str> = loaded
                    .servers
                    .iter()
                    .map(|server| server.name.as_str())
                    .collect();
                let suggestion = names
                    .iter()
                    .find(|candidate| edit_distance(candidate, name) <= 2)
                    .map(|candidate| format!(" Did you mean \"{candidate}\"?"))
                    .unwrap_or_default();
                let note = untrusted_note
                    .as_ref()
                    .map(|note| format!(" {note}"))
                    .unwrap_or_default();
                let configured = if names.is_empty() {
                    "none".to_owned()
                } else {
                    names.join(", ")
                };
                (output.error)(&format!(
                    "No MCP server named \"{name}\".{suggestion}{note} Configured: {configured}."
                ));
                return 1;
            };
            if parsed.has("local") && entry.scope != Some(super::config::McpScope::Project) {
                (output.error)(&format!(
                    "MCP server \"{name}\" is defined in {}, not in the project; omit --local.",
                    entry.source
                ));
                return 1;
            }
            if let Some(provider) = config_auth_provider(&entry.config) {
                (output.error)(&format!(
                    "MCP server \"{name}\" uses the credentials of provider \"{provider}\". Run \"{app} auth {command} {provider}\"."
                ));
                return 1;
            }
            let connection = create_connection(entry, &options, &credentials, &provider_token);
            let Some(url) = connection.oauth_url() else {
                (output.error)(&format!(
                    "MCP server \"{name}\" does not use OAuth. Only HTTP servers without an Authorization header do."
                ));
                return 1;
            };
            if command == "logout" {
                let removed = match credentials.remove(name, &url) {
                    Ok(removed) => removed,
                    Err(error) => {
                        (output.error)(&format!(
                            "Failed to remove stored credentials for MCP server \"{name}\": {error}"
                        ));
                        return 1;
                    }
                };
                (output.log)(&if removed {
                    format!("Signed out of MCP server \"{name}\".")
                } else {
                    format!("No stored credentials for MCP server \"{name}\".")
                });
                return 0;
            }
            let timeout = match parsed.value("timeout") {
                None => DEFAULT_LOGIN_TIMEOUT_SECONDS,
                Some(value) => value.trim().parse::<f64>().unwrap_or(f64::NAN),
            };
            if !timeout.is_finite() || timeout <= 0.0 {
                (output.error)("--timeout must be a positive number of seconds.");
                return 1;
            }
            let code = login(
                entry,
                &connection,
                &url,
                timeout,
                &options,
                &credentials,
                &output,
            )
            .await;
            connection.close().await;
            code
        }
        _ => {
            (output.error)(&format!("Unknown mcp command \"{command}\".\n{hint}"));
            1
        }
    }
}

fn add(
    args: &[String],
    project_config: &Path,
    options: &McpCommandOptions,
    output: &Output,
) -> i32 {
    let app = app_name(options);
    let hint = help_hint(options);
    let usage = format!(
        "Usage: {app} mcp add <server> [options] (--url <url> | -- <command> [args...])\n{hint}"
    );
    let known = [
        ("local", Kind::Flag),
        ("url", Kind::Value),
        ("env", Kind::List),
        ("cwd", Kind::Value),
        ("header", Kind::List),
        ("bearer-token-env-var", Kind::Value),
        ("oauth-client-id", Kind::Value),
        ("oauth-client-secret", Kind::Value),
        ("oauth-callback-port", Kind::Value),
        ("oauth-client-name", Kind::Value),
        ("oauth-client-registration", Kind::Value),
        ("exposure", Kind::Value),
        ("description", Kind::Value),
    ];
    let Some(parsed) = parse_options(args, &known, output, &hint, 2) else {
        return 1;
    };
    let name = parsed.positional.first();
    let command: Vec<&String> = parsed.positional.iter().skip(1).collect();
    let url = parsed.value("url");
    let Some(name) = name.filter(|_| url.is_none() == !command.is_empty()) else {
        (output.error)(&usage);
        return 1;
    };
    let http_only = [
        "header",
        "bearer-token-env-var",
        "oauth-client-id",
        "oauth-client-secret",
        "oauth-callback-port",
        "oauth-client-name",
        "oauth-client-registration",
    ];
    let stdio_only = ["env", "cwd"];
    let misplaced = (if url.is_none() {
        &http_only[..]
    } else {
        &stdio_only[..]
    })
    .iter()
    .find(|option| parsed.has(option));
    if let Some(misplaced) = misplaced {
        (output.error)(&format!(
            "--{misplaced} only applies to {}.",
            if url.is_none() {
                "HTTP servers (--url)"
            } else {
                "stdio servers"
            }
        ));
        return 1;
    }
    let mut config = Map::new();
    if let Some(url) = &url {
        let Some(mut headers) = parse_pairs("header", parsed.lists.get("header"), output) else {
            return 1;
        };
        if let Some(bearer) = parsed.value("bearer-token-env-var") {
            headers.insert(
                "Authorization".into(),
                Value::String(format!("Bearer ${{{bearer}}}")),
            );
        }
        let mut oauth = Map::new();
        if let Some(value) = parsed.value("oauth-client-id") {
            oauth.insert("clientId".into(), Value::String(value));
        }
        if let Some(value) = parsed.value("oauth-client-secret") {
            oauth.insert("clientSecret".into(), Value::String(value));
        }
        if let Some(port) = parsed.value("oauth-callback-port") {
            let number = port
                .trim()
                .parse::<f64>()
                .ok()
                .and_then(serde_json::Number::from_f64);
            oauth.insert(
                "callbackPort".into(),
                number.map_or(Value::Null, Value::Number),
            );
        }
        if let Some(value) = parsed.value("oauth-client-name") {
            oauth.insert("clientName".into(), Value::String(value));
        }
        if let Some(value) = parsed.value("oauth-client-registration") {
            oauth.insert("clientRegistration".into(), Value::String(value));
        }
        config.insert("url".into(), Value::String(url.clone()));
        if !headers.is_empty() {
            config.insert("headers".into(), Value::Object(headers));
        }
        if !oauth.is_empty() {
            config.insert("oauth".into(), Value::Object(oauth));
        }
    } else {
        let Some(env) = parse_pairs("env", parsed.lists.get("env"), output) else {
            return 1;
        };
        let (executable, command_args) = command
            .split_first()
            .expect("INFALLIBLE: a stdio server has a command");
        config.insert("command".into(), Value::String((*executable).clone()));
        if !command_args.is_empty() {
            config.insert(
                "args".into(),
                Value::Array(
                    command_args
                        .iter()
                        .map(|arg| Value::String((*arg).clone()))
                        .collect(),
                ),
            );
        }
        if !env.is_empty() {
            config.insert("env".into(), Value::Object(env));
        }
        if let Some(cwd) = parsed.value("cwd") {
            config.insert("cwd".into(), Value::String(cwd));
        }
    }
    if let Some(exposure) = parsed.value("exposure") {
        config.insert("exposure".into(), Value::String(exposure));
    }
    if let Some(description) = parsed.value("description") {
        config.insert("description".into(), Value::String(description));
    }
    let validated = match validate_mcp_server_config(name, &Value::Object(config)) {
        Ok(validated) => validated,
        Err(error) => {
            (output.error)(&error);
            return 1;
        }
    };
    let project = parsed.has("local");
    let path = if project {
        project_config.to_owned()
    } else {
        options.agent_dir.join("mcp.json")
    };
    let scope = if project { "project" } else { "global" };
    let replaced = match add_mcp_server_config(&path, name, &validated) {
        Ok(replaced) => replaced,
        Err(error) => {
            (output.error)(&format!("Could not update {}: {error}", path.display()));
            return 1;
        }
    };
    (output.log)(&format!(
        "{} {scope} MCP server \"{name}\" in {}.",
        if replaced { "Replaced" } else { "Added" },
        path.display()
    ));
    let trusted = ProjectTrustStore::new(&options.environment, &options.agent_dir)
        .get(&options.cwd)
        .ok()
        .flatten()
        == Some(true);
    if project && !trusted {
        (output.log)(&format!(
            "The project is not trusted, so {} is ignored until you start {app} in the project and trust it.",
            path.display()
        ));
    }
    let may_need_sign_in = match &validated {
        McpServerConfig::Http(config) => !config
            .headers
            .iter()
            .flatten()
            .any(|(header, _)| header.eq_ignore_ascii_case("authorization")),
        McpServerConfig::Stdio(_) => false,
    };
    (output.log)(&format!(
        "Check it with: {app} mcp list{}",
        if may_need_sign_in {
            format!(". If it requires sign-in: {app} mcp login {name}")
        } else {
            String::new()
        }
    ));
    0
}

fn remove(
    args: &[String],
    project_config: &Path,
    options: &McpCommandOptions,
    output: &Output,
) -> i32 {
    let app = app_name(options);
    let hint = help_hint(options);
    let Some(parsed) = parse_options(args, &[("local", Kind::Flag)], output, &hint, usize::MAX)
    else {
        return 1;
    };
    let (Some(name), true) = (parsed.positional.first(), parsed.positional.len() <= 1) else {
        (output.error)(&format!("Usage: {app} mcp remove <server> [-l]\n{hint}"));
        return 1;
    };
    let project = parsed.has("local");
    let path = if project {
        project_config.to_owned()
    } else {
        options.agent_dir.join("mcp.json")
    };
    let scope = if project { "project" } else { "global" };
    match remove_mcp_server_config(&path, name) {
        Err(error) => {
            (output.error)(&format!("Could not update {}: {error}", path.display()));
            return 1;
        }
        Ok(true) => {
            (output.log)(&format!(
                "Removed {scope} MCP server \"{name}\" from {}.",
                path.display()
            ));
            return 0;
        }
        Ok(false) => {}
    }
    let other = load_mcp_config(&LoadMcpConfigOptions {
        agent_dir: options.agent_dir.clone(),
        cwd: options.cwd.clone(),
        project_trusted: true,
        config_dir_name: config_dir_name(options),
    })
    .servers
    .into_iter()
    .find(|server| server.name == *name && server.scope.map(|scope| scope.as_str()) != Some(scope));
    let note = other
        .map(|other| {
            format!(
                " It is defined in {}{}.",
                other.source,
                if other.scope == Some(super::config::McpScope::Project) {
                    "; use --local"
                } else {
                    "; omit --local"
                }
            )
        })
        .unwrap_or_default();
    (output.error)(&format!(
        "No {scope} MCP server named \"{name}\" in {}.{note}",
        path.display()
    ));
    1
}

struct ServerReport {
    value: Map<String, Value>,
    state: Option<ServerState>,
    tools: Vec<String>,
    tool_exposure: Map<String, Value>,
    resources: bool,
    error: Option<String>,
}

impl ServerReport {
    fn into_json(self) -> Value {
        let mut value = self.value;
        value.insert(
            "state".into(),
            json!(self.state.map_or("disabled", ServerState::as_str)),
        );
        value.insert("tools".into(), json!(self.tools));
        if !self.tool_exposure.is_empty() {
            value.insert("toolExposure".into(), Value::Object(self.tool_exposure));
        }
        if self.resources {
            value.insert("resources".into(), json!(true));
        }
        if let Some(error) = self.error {
            value.insert("error".into(), json!(error));
        }
        Value::Object(value)
    }
}

async fn report_server(
    entry: &McpServerEntry,
    options: &McpCommandOptions,
    credentials: &Arc<McpOAuthCredentialStore>,
    provider_token: &ProviderToken,
) -> ServerReport {
    let auth_provider = config_auth_provider(&entry.config);
    let exposure = super::exposure_of(entry).as_str();
    let enabled = config_enabled(&entry.config) != Some(false);
    let mut value = Map::new();
    value.insert("name".into(), json!(entry.name));
    value.insert(
        "scope".into(),
        json!(entry.scope.map_or("global", |scope| scope.as_str())),
    );
    value.insert("source".into(), json!(entry.source));
    if let Some(path) = &entry.override_path {
        value.insert("override".into(), json!(path));
    }
    value.insert("enabled".into(), json!(enabled));
    value.insert("exposure".into(), json!(exposure));
    value.insert("transport".into(), json!(describe_transport(entry)));
    if let Some(provider) = &auth_provider {
        value.insert("authProvider".into(), json!(provider));
    }
    if !enabled {
        return ServerReport {
            value,
            state: None,
            tools: Vec::new(),
            tool_exposure: Map::new(),
            resources: false,
            error: None,
        };
    }
    let connection = create_connection(entry, options, credentials, provider_token);
    let _ = connection.get_client().await;
    let state = connection.state();
    let tools: Vec<String> = connection
        .tools()
        .iter()
        .map(|tool| tool.name.clone())
        .collect();
    let tool_exposure = connection
        .tools()
        .iter()
        .filter_map(|tool| {
            let tool_exposure = get_mcp_tool_exposure(&entry.config, &tool.name).as_str();
            (tool_exposure != exposure).then(|| (tool.name.clone(), json!(tool_exposure)))
        })
        .collect();
    let resources = connection.has_resources();
    let error = if connection.state() != ServerState::Connected {
        connection.error().filter(|error| !error.is_empty())
    } else {
        None
    };
    connection.close().await;
    ServerReport {
        value,
        state: Some(state),
        tools,
        tool_exposure,
        resources,
        error,
    }
}

async fn list(
    loaded: &LoadedMcpConfig,
    json_output: bool,
    untrusted_note: Option<String>,
    options: &McpCommandOptions,
    credentials: &Arc<McpOAuthCredentialStore>,
    provider_token: &ProviderToken,
    output: &Output,
) -> i32 {
    let reports = futures::future::join_all(
        loaded
            .servers
            .iter()
            .map(|entry| report_server(entry, options, credentials, provider_token)),
    )
    .await;
    let failed = !loaded.errors.is_empty()
        || reports.iter().any(|report| {
            report
                .state
                .is_some_and(|state| state != ServerState::Connected)
        });
    if json_output {
        let mut document = Map::new();
        document.insert(
            "servers".into(),
            Value::Array(reports.into_iter().map(ServerReport::into_json).collect()),
        );
        document.insert("errors".into(), json!(loaded.errors));
        if let Some(note) = &untrusted_note {
            document.insert("note".into(), json!(note));
        }
        (output.log)(&serde_json::to_string_pretty(&Value::Object(document)).unwrap_or_default());
        return i32::from(failed);
    }
    let app = app_name(options);
    if reports.is_empty() && loaded.errors.is_empty() {
        (output.log)(&format!(
            "No MCP servers configured. Add them to {} or {}.",
            options.agent_dir.join("mcp.json").display(),
            pixy_identity::MCP_CONFIG_PATH
        ));
    }
    for report in &reports {
        let field = |name: &str| {
            report
                .value
                .get(name)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        };
        let state = match report.state {
            Some(ServerState::Connected) => format!(
                "connected, {} tool{}",
                report.tools.len(),
                if report.tools.len() == 1 { "" } else { "s" }
            ),
            Some(ServerState::NeedsAuth) => "needs sign-in".to_owned(),
            other => other.map_or("disabled", ServerState::as_str).to_owned(),
        };
        (output.log)(&format!(
            "{}: {state} ({}, {})",
            field("name"),
            field("exposure"),
            field("scope")
        ));
        (output.log)(&format!("  {}", field("transport")));
        if let Some(path) = report.value.get("override").and_then(Value::as_str) {
            (output.log)(&format!("  project override: {path}"));
        }
        if report.state == Some(ServerState::NeedsAuth) {
            (output.log)(
                &match report.value.get("authProvider").and_then(Value::as_str) {
                    Some(provider) => format!("  sign in with: /login {provider} in {app}"),
                    None => format!("  sign in with: {app} mcp login {}", field("name")),
                },
            );
        }
        if !report.tools.is_empty() {
            let tools: Vec<String> = report
                .tools
                .iter()
                .map(
                    |tool| match report.tool_exposure.get(tool).and_then(Value::as_str) {
                        Some(exposure) => format!("{tool} [{exposure}]"),
                        None => tool.clone(),
                    },
                )
                .collect();
            (output.log)(&format!("  tools: {}", tools.join(", ")));
        }
        if report.resources {
            (output.log)("  offers resources");
        }
        if let Some(error) = &report.error {
            (output.log)(&format!(
                "  {}",
                error.split('\n').collect::<Vec<_>>().join("\n  ")
            ));
        }
    }
    for config_error in &loaded.errors {
        (output.log)(&format!("config error: {config_error}"));
    }
    if let Some(note) = &untrusted_note {
        (output.log)(note);
    }
    i32::from(failed)
}

struct CliPrompt {
    name: String,
    log: CliLine,
    open_url: McpOpenUrl,
    interactive: bool,
}

impl McpSignInPrompt for CliPrompt {
    fn show_authorization_url(&self, url: &url::Url) {
        (self.log)(&format!(
            "Sign in to MCP server \"{}\" in your browser:\n{}",
            self.name,
            url.as_str()
        ));
        (self.open_url)(url.as_str());
    }

    fn prompt_for_redirect_url(&self, signal: AbortSignal) -> BoxFuture<'static, Option<String>> {
        let interactive = self.interactive;
        async move {
            if !interactive {
                signal.cancelled().await;
                return None;
            }
            let token = super::manager::token_from_signal(&signal);
            let (answer, received) = tokio::sync::oneshot::channel();
            std::thread::spawn(move || {
                let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return;
                };
                let Ok(mut input) = TerminalInput::standard() else {
                    return;
                };
                let line = runtime.block_on(question_terminal(
                    "If the browser cannot reach this machine, paste the URL it was redirected to: ",
                    &mut input,
                    &mut std::io::stderr(),
                    &token,
                    None,
                ));
                let _ = answer.send(line.ok());
            });
            received.await.ok().flatten()
        }
        .boxed()
    }
}

async fn login(
    entry: &McpServerEntry,
    connection: &McpServerConnection,
    url: &str,
    timeout_seconds: f64,
    options: &McpCommandOptions,
    credentials: &Arc<McpOAuthCredentialStore>,
    output: &Output,
) -> i32 {
    let name = &entry.name;
    if connection.get_client().await.is_ok() {
        (output.log)(&format!(
            "Already signed in to MCP server \"{name}\" ({} tools).",
            connection.tools().len()
        ));
        return 0;
    }
    if connection.state() != ServerState::NeedsAuth {
        (output.error)(&format!(
            "MCP server \"{name}\" failed to connect: {}",
            connection
                .error()
                .unwrap_or_else(|| "unknown error".to_owned())
        ));
        return 1;
    }
    let open_url: McpOpenUrl = options
        .open_url
        .clone()
        .unwrap_or_else(|| Arc::new(|url| open_browser(HostPlatform::current(), url)));
    let interactive = options.environment.stdin_is_tty() && options.open_url.is_none();
    let timeout = AbortController::new();
    let timer = {
        let timeout = timeout.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs_f64(timeout_seconds)).await;
            timeout.abort();
        })
    };
    let settings = match connection.oauth_settings() {
        Ok(settings) => settings,
        Err(error) => {
            timer.abort();
            (output.error)(&format!(
                "Sign-in to MCP server \"{name}\" failed: {}",
                error.message()
            ));
            return 1;
        }
    };
    let result = sign_in_mcp_server(SignInMcpServerOptions {
        server_url: url.to_owned(),
        store: credentials.for_server(name, url),
        settings,
        challenge: connection.challenge(),
        prompt: Arc::new(CliPrompt {
            name: name.clone(),
            log: output.log.clone(),
            open_url,
            interactive,
        }),
        signal: Some(timeout.signal()),
        fetch: super::runtime::environment_fetch(&options.fetch, &options.environment),
    })
    .await;
    timer.abort();
    if let Err(error) = result {
        (output.error)(
            &if matches!(error, McpFailure::OAuth(OAuthFailure::SignInCancelled)) {
                format!(
                    "Sign-in to MCP server \"{name}\" was cancelled or not completed within {} seconds.",
                    js_round(timeout_seconds)
                )
            } else {
                format!(
                    "Sign-in to MCP server \"{name}\" failed: {}",
                    error.message()
                )
            },
        );
        return 1;
    }
    connection.clear_challenge();
    if let Err(error) = connection.reconnect().await {
        (output.error)(&format!("Signed in, but {}", error.message()));
        return 1;
    }
    (output.log)(&format!(
        "Signed in to MCP server \"{name}\" ({} tools).",
        connection.tools().len()
    ));
    0
}

fn js_round(value: f64) -> String {
    ryu_js::Buffer::new()
        .format((value + 0.5).floor())
        .to_owned()
}
