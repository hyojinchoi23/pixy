use std::{
    collections::{BTreeMap, HashMap},
    io,
    path::{Path, PathBuf},
    sync::{Arc, Weak},
    time::Duration,
};

#[cfg(unix)]
use std::{
    fs::Permissions,
    os::unix::{
        fs::{PermissionsExt, symlink},
        net::SocketAddr,
    },
};

use parking_lot::Mutex;
use pixy_agent::types::AgentToolResult;
use pixy_ai::types::InputContent;
use serde_json::Value;
use tempfile::TempDir;
#[cfg(unix)]
use tokio::net::UnixListener;
#[cfg(windows)]
use tokio::net::windows::named_pipe::ServerOptions;
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    sync::{OnceCell, watch},
    task::{JoinHandle, JoinSet},
    time::Instant,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{session::Inner, shell_tasks::ShellTasks};
use crate::{
    cli::tool_command::{
        CALL_ENV, DESCRIBE, Invocation, LIST, MCP_CALL, MCP_DESCRIBE, MCP_LIST, Request, Response,
        SEARCH, SOCKET_ENV, TASK, TASK_USAGE, printed_output_schema, tool_help,
    },
    core::{
        extensions::{CallableTool, ExecuteToolOptions, McpToolIdentity},
        session_environment::SessionEnvironment,
        tools::bash::EnvOverrides,
    },
    extensions::codemode::{
        execute::McpOutput,
        tool::{first_sentence, minimal_argument_summary, minimal_result_shape},
    },
    utils::platform::{HostPlatform, temp_dir},
};

pub(crate) struct BashCommands {
    state: Arc<BridgeState>,
    server: OnceCell<Arc<Server>>,
}

struct BridgeState {
    session: Weak<Inner>,
    tasks: Arc<ShellTasks>,
    calls: Mutex<HashMap<Uuid, Arc<CallState>>>,
}

struct Server {
    task: JoinHandle<()>,
    dir: TempDir,
    socket: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct CallState {
    generation: u64,
    parent_id: String,
    signal: CancellationToken,
    images: Mutex<Option<Vec<InputContent>>>,
    task_waits: watch::Sender<TaskWaitTiming>,
}

#[derive(Default)]
struct TaskWaitTiming {
    active: usize,
    started: Option<Instant>,
    paused: Duration,
}

struct TaskWaitGuard<'a>(&'a watch::Sender<TaskWaitTiming>);

impl CallState {
    fn begin_task_wait(&self) -> TaskWaitGuard<'_> {
        self.task_waits.send_modify(|waits| {
            if waits.active == 0 {
                waits.started = Some(Instant::now());
            }
            waits.active += 1;
        });
        TaskWaitGuard(&self.task_waits)
    }
}

impl Drop for TaskWaitGuard<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|waits| {
            waits.active -= 1;
            if waits.active == 0
                && let Some(started) = waits.started.take()
            {
                waits.paused += started.elapsed();
            }
        });
    }
}

pub(crate) struct BashCommandCall {
    state: Arc<BridgeState>,
    call: Arc<CallState>,
    token: Uuid,
    server: Option<Arc<Server>>,
}

impl BashCommandCall {
    pub(crate) fn generation(&self) -> u64 {
        self.call.generation
    }

    pub(crate) async fn auto_detach(
        &self,
        first_deadline: Instant,
        detach: impl FnOnce() -> bool,
    ) -> bool {
        let mut clock = self.call.task_waits.subscribe();
        loop {
            let deadline = {
                let waits = clock.borrow_and_update();
                if waits.active == 0 {
                    let deadline = first_deadline + waits.paused;
                    if deadline <= Instant::now() {
                        return detach();
                    }
                    Some(deadline)
                } else {
                    None
                }
            };
            if let Some(deadline) = deadline {
                let _ = tokio::time::timeout_at(deadline, clock.changed()).await;
            } else {
                let _ = clock.changed().await;
            }
        }
    }

    pub(crate) fn close_image_attachments(&self) -> Vec<InputContent> {
        self.call.images.lock().take().unwrap_or_default()
    }

    pub(crate) fn finish(self) -> Vec<InputContent> {
        self.remove();
        self.close_image_attachments()
    }

    fn remove(&self) -> Option<Arc<CallState>> {
        let call = self.state.calls.lock().remove(&self.token)?;
        call.signal.cancel();
        Some(call)
    }
}

impl Drop for BashCommandCall {
    fn drop(&mut self) {
        self.remove();
    }
}

impl BashCommands {
    pub(super) fn new(session: &Arc<Inner>) -> Self {
        Self {
            state: Arc::new(BridgeState {
                session: Arc::downgrade(session),
                tasks: session.shell_tasks.clone(),
                calls: Mutex::default(),
            }),
            server: OnceCell::new(),
        }
    }

    pub(crate) async fn begin(
        &self,
        parent_id: String,
        signal: Option<&CancellationToken>,
        env: &mut EnvOverrides,
    ) -> Result<BashCommandCall, String> {
        let session = self
            .state
            .session
            .upgrade()
            .ok_or("Pixy session has ended")?;
        let dir = temp_dir(HostPlatform::current(), &session.environment);
        let mut call = self.register_call(parent_id, signal);
        let server = self
            .server
            .get_or_try_init(|| async { self.start(&dir, &session.environment).map(Arc::new) })
            .await
            .map_err(|error| format!("Cannot start the Pixy tool bridge: {error}"))?;
        #[cfg(unix)]
        let path_key = "PATH".to_owned();
        #[cfg(windows)]
        let path_key = env
            .keys()
            .find(|key| key.eq_ignore_ascii_case("PATH"))
            .cloned()
            .unwrap_or_else(|| "PATH".to_owned());
        let path = env
            .get(&path_key)
            .and_then(Option::as_deref)
            .unwrap_or_default();
        let path = std::env::join_paths(
            std::iter::once(server.dir.path().to_path_buf()).chain(std::env::split_paths(path)),
        )
        .map_err(|error| error.to_string())?;
        call.server = Some(server.clone());
        env.insert(path_key, Some(path.to_string_lossy().into_owned()));
        env.insert(
            SOCKET_ENV.to_owned(),
            Some(server.socket.to_string_lossy().into_owned()),
        );
        env.insert(CALL_ENV.to_owned(), Some(call.token.to_string()));
        Ok(call)
    }

    fn register_call(
        &self,
        parent_id: String,
        signal: Option<&CancellationToken>,
    ) -> BashCommandCall {
        let token = Uuid::new_v4();
        let call = Arc::new(CallState {
            generation: self.state.tasks.generation(),
            parent_id,
            signal: signal
                .map(CancellationToken::child_token)
                .unwrap_or_default(),
            images: Mutex::new(Some(Vec::new())),
            task_waits: watch::Sender::default(),
        });
        self.state.calls.lock().insert(token, call.clone());
        BashCommandCall {
            state: self.state.clone(),
            call,
            token,
            server: None,
        }
    }

    #[cfg(unix)]
    fn start(&self, parent: &Path, environment: &SessionEnvironment) -> io::Result<Server> {
        let (dir, socket) = bridge_endpoint(parent)?;
        install_bridge_commands(dir.path(), environment)?;
        let listener = UnixListener::bind(&socket)?;
        let state = self.state.clone();
        let task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    result = listener.accept() => {
                        let Ok((stream, _)) = result else { break };
                        let state = state.clone();
                        connections.spawn(async move {
                            let _ = serve_request(stream, &state).await;
                        });
                    }
                    _ = connections.join_next(), if !connections.is_empty() => {}
                }
            }
        });
        Ok(Server { task, dir, socket })
    }

    #[cfg(windows)]
    fn start(&self, parent: &Path, environment: &SessionEnvironment) -> io::Result<Server> {
        let dir = tempfile::Builder::new()
            .prefix("pixy-")
            .tempdir_in(parent)?;
        install_bridge_commands(dir.path(), environment)?;
        let name = format!(r"\\.\pipe\pixy-tool-{}", Uuid::new_v4());
        let socket = PathBuf::from(&name);
        let mut listener = ServerOptions::new()
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .create(&name)?;
        let state = self.state.clone();
        let task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    result = listener.connect() => {
                        if result.is_err() {
                            break;
                        }
                        let Ok(next) = ServerOptions::new().reject_remote_clients(true).create(&name)
                        else { break };
                        let stream = std::mem::replace(&mut listener, next);
                        let state = state.clone();
                        connections.spawn(async move {
                            let _ = serve_request(stream, &state).await;
                        });
                    }
                    _ = connections.join_next(), if !connections.is_empty() => {}
                }
            }
        });
        Ok(Server { task, dir, socket })
    }
}

#[cfg(unix)]
fn bridge_endpoint(parent: &Path) -> io::Result<(TempDir, PathBuf)> {
    const PREFIX: &str = "pixy-";
    const RANDOM_SAMPLE: &str = "xxxxxx";
    const SOCKET: &str = "tool.sock";

    let candidate = parent.join(format!("{PREFIX}{RANDOM_SAMPLE}")).join(SOCKET);
    let parent = if SocketAddr::from_pathname(candidate).is_ok() {
        parent
    } else if cfg!(target_os = "android") {
        Path::new("/data/local/tmp")
    } else {
        Path::new("/tmp")
    };
    let dir = tempfile::Builder::new()
        .prefix(PREFIX)
        .rand_bytes(RANDOM_SAMPLE.len())
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(parent)?;
    let socket = dir.path().join(SOCKET);
    Ok((dir, socket))
}

fn install_bridge_commands(dir: &Path, environment: &SessionEnvironment) -> io::Result<()> {
    let executable = environment.executable_path()?;
    for name in ["pixy", "webfetch", "mcp"] {
        #[cfg(unix)]
        symlink(&executable, dir.join(name))?;
        #[cfg(windows)]
        write_windows_command(dir, &executable, name)?;
    }
    Ok(())
}

#[cfg(windows)]
fn write_windows_command(dir: &Path, executable: &Path, name: &str) -> io::Result<()> {
    use crate::{cli::tool_command::COMMAND_ARG, utils::paths::strip_verbatim_prefix};

    let executable = strip_verbatim_prefix(executable);
    let executable = executable.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "Executable path is not valid UTF-8",
        )
    })?;
    let sh_path = executable.replace('\\', "/").replace('\'', "'\\''");
    std::fs::write(
        dir.join(name),
        format!("#!/bin/sh\nexec '{sh_path}' {COMMAND_ARG} {name} \"$@\"\n"),
    )?;
    let cmd_path = executable.replace('%', "%%");
    std::fs::write(
        dir.join(format!("{name}.cmd")),
        format!(
            "@echo off\r\nsetlocal DisableDelayedExpansion\r\n\"{cmd_path}\" {COMMAND_ARG} {name} %*\r\n"
        ),
    )
}

async fn serve_request(
    stream: impl AsyncRead + AsyncWrite + Unpin,
    state: &BridgeState,
) -> io::Result<()> {
    let mut stream = BufReader::new(stream);
    let mut line = String::new();
    if stream.read_line(&mut line).await? == 0 {
        return Ok(());
    }
    let response = match serde_json::from_str::<Request>(&line) {
        Ok(request)
            if request.invocation.tool == TASK && request.invocation.args["action"] == "wait" =>
        {
            tokio::select! {
                biased;
                read = stream.fill_buf() => return read.map(|_| ()),
                response = state.handle(request) => response,
            }
        }
        Ok(request) => state.handle(request).await,
        Err(error) => Response::failure(format!("Invalid tool request: {error}")),
    };
    let mut line = serde_json::to_vec(&response)?;
    line.push(b'\n');
    stream.write_all(&line).await
}

fn tool_summary(tool: &CallableTool, name: &str) -> String {
    let decl = tool.tool.declaration();
    let args = minimal_argument_summary(&decl.parameters);
    let summary = first_sentence(&decl.description);
    match printed_output_schema(
        tool.tool.output_schema.as_ref(),
        remote_mcp_identity(tool).is_some(),
    ) {
        Some(schema) => format!(
            "{name} {{{args}}} -> {} - {summary}",
            minimal_result_shape(Some(schema))
        ),
        None => format!("{name} {{{args}}} - {summary}"),
    }
}

fn remote_mcp_identity(tool: &CallableTool) -> Option<(&str, &str)> {
    match tool.mcp_identity.as_ref()? {
        McpToolIdentity::Tool { server, tool } => Some((server, tool)),
        McpToolIdentity::Resource { .. } => None,
    }
}

fn mcp_list_text(servers: Vec<String>, tools: &[CallableTool]) -> String {
    let mut groups: BTreeMap<&str, Vec<_>> = servers
        .iter()
        .map(|server| (server.as_str(), Vec::new()))
        .collect();
    for tool in tools {
        if let Some((server, name)) = remote_mcp_identity(tool) {
            groups.entry(server).or_default().push((name, tool));
        }
    }
    let mut lines = Vec::new();
    for (server, mut tools) in groups {
        lines.push(format!("{server}:"));
        tools.sort_by_key(|(name, _)| *name);
        for (name, tool) in tools {
            lines.push(format!("  {}", tool_summary(tool, name)));
        }
    }
    lines.join("\n")
}

fn mcp_search_text(term: &str, tools: &[CallableTool]) -> String {
    let term = term.to_lowercase();
    let mut matches = tools
        .iter()
        .filter_map(|tool| {
            let (server, name) = remote_mcp_identity(tool)?;
            let description = &tool.tool.declaration().description;
            (name.to_lowercase().contains(&term) || description.to_lowercase().contains(&term))
                .then_some((server, name, description))
        })
        .collect::<Vec<_>>();
    matches.sort_unstable_by_key(|&(server, name, _)| (server, name));
    matches
        .into_iter()
        .map(|(server, name, description)| {
            format!("{server} {name} - {}", first_sentence(description))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn mcp_response(payload: McpOutput<'_>, pretty: bool, is_error: bool) -> Response {
    let verbatim = matches!(payload, McpOutput::Text(_));
    match payload.render(pretty) {
        Ok(text) => Response {
            ok: !is_error,
            verbatim,
            ..Response::success(text)
        },
        Err(error) => Response::failure(error.to_string()),
    }
}

impl BridgeState {
    async fn handle(&self, request: Request) -> Response {
        let call = Uuid::parse_str(&request.call)
            .ok()
            .and_then(|token| self.calls.lock().get(&token).cloned());
        let Some(call) = call.filter(|call| !call.signal.is_cancelled()) else {
            return Response::failure("Invalid or expired Bash tool call");
        };
        let stale =
            || Response::failure("This shell belongs to an earlier conversation generation.");
        let mut generation = self.tasks.watch_generation();
        if *generation.borrow_and_update() != call.generation {
            return stale();
        }
        tokio::select! {
            biased;
            _ = generation.changed() => stale(),
            response = self.handle_current(request.invocation, &call) => response,
        }
    }

    async fn handle_current(&self, invocation: Invocation, call: &CallState) -> Response {
        let Some(session) = self.session.upgrade() else {
            return Response::failure("Pixy session has ended");
        };
        let Invocation {
            tool: command,
            mut args,
            options,
        } = invocation;
        if command == TASK {
            if !session.settings.lock().bash_background_tasks_enabled() {
                return Response::failure("Unknown Pixy command: task");
            }
            if args["action"] == "help" {
                return Response::success(TASK_USAGE.to_owned());
            }
            let tasks = session.shell_tasks.clone();
            drop(session);
            let _wait = (args["action"] == "wait").then(|| call.begin_task_wait());
            return tasks.handle(args, &call.signal).await;
        }
        let loadout = session.tool_loadout();
        let tools = loadout
            .as_ref()
            .map_or(&[][..], |loadout| loadout.shell_tools());
        if command == LIST {
            let mut tools: Vec<_> = tools.iter().collect();
            tools.sort_by(|a, b| a.tool.declaration().name.cmp(&b.tool.declaration().name));
            let text = tools
                .iter()
                .map(|tool| tool_summary(tool, &tool.tool.declaration().name))
                .collect::<Vec<_>>()
                .join("\n");
            return Response::success(text);
        }
        if command == MCP_LIST {
            return Response::success(mcp_list_text(session.runner().mcp_server_names(), tools));
        }
        if command == SEARCH {
            let Some(term) = args.as_str() else {
                return Response::failure("Tool search requires a term");
            };
            return Response::success(mcp_search_text(term, tools));
        }
        let tool = if matches!(command.as_str(), MCP_CALL | MCP_DESCRIBE) {
            let (Some(server), Some(name)) = (args["server"].as_str(), args["tool"].as_str())
            else {
                return Response::failure("MCP commands require a server and a tool name");
            };
            let Some(tool) = tools
                .iter()
                .find(|tool| remote_mcp_identity(tool) == Some((server, name)))
            else {
                return Response::failure(format!("Tool {server}/{name} not found"));
            };
            args = args["args"].take();
            tool
        } else {
            let name = if command == DESCRIBE {
                let Some(name) = args.as_str() else {
                    return Response::failure("Tool description requires a name");
                };
                name
            } else {
                &command
            };
            let Some(tool) = tools
                .iter()
                .find(|tool| tool.tool.declaration().name == name)
            else {
                return Response::failure(format!("Tool {name} not found"));
            };
            tool
        };
        if matches!(command.as_str(), DESCRIBE | MCP_DESCRIBE) {
            return match serde_json::to_string_pretty(tool.tool.declaration().as_ref()) {
                Ok(text) => Response::success(text),
                Err(error) => Response::failure(error.to_string()),
            };
        }
        let declaration = tool.tool.declaration();
        let mcp = remote_mcp_identity(tool);
        if options.help {
            let usage = if command == MCP_CALL
                && let Some((server, name)) = mcp
            {
                format!("mcp call {server} {name}")
            } else {
                format!("pixy tool {}", declaration.name)
            };
            return match tool_help(
                &usage,
                &declaration.description,
                &declaration.parameters,
                printed_output_schema(tool.tool.output_schema.as_ref(), mcp.is_some()),
                mcp.is_some(),
            ) {
                Ok(text) => Response::success(text),
                Err(error) => Response::failure(error.to_string()),
            };
        }
        let pretty = options.pretty;
        let is_mcp = mcp.is_some();
        let args = match options.arguments(args, &declaration.parameters) {
            Ok(args) => args,
            Err(error) => return Response::failure(error),
        };
        let name = declaration.name.clone();
        let image_name = args
            .get("path")
            .and_then(Value::as_str)
            .and_then(|path| Path::new(path).file_name())
            .and_then(|name| name.to_str())
            .unwrap_or(&name)
            .replace(['\r', '\n'], " ");
        let outcome = session
            .execute_nested_tool_call(
                &call.parent_id,
                &name,
                args,
                ExecuteToolOptions {
                    signal: Some(call.signal.clone()),
                    on_update: None,
                },
                Some(tool.tool.clone()),
            )
            .await;
        let AgentToolResult {
            content,
            structured_content,
            ..
        } = outcome.result;
        if is_mcp && let Some(payload) = structured_content.as_ref().and_then(McpOutput::select) {
            return mcp_response(payload, pretty, outcome.is_error);
        }
        let mut text = Vec::new();
        let mut images = call.images.lock();
        for block in content.into_iter().flatten() {
            match block {
                InputContent::Text(block) => text.push(block.text),
                InputContent::Image(_) => {
                    if let Some(images) = images.as_mut() {
                        images.push(block);
                        text.push(format!("[image attached: {image_name}]"));
                    }
                }
            }
        }
        let text = text.join("\n");
        if outcome.is_error {
            Response::failure(if text.is_empty() {
                format!("Tool {name} failed")
            } else {
                text
            })
        } else {
            Response::success(text)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::tool_command::write_response;
    use pixy_agent::types::AgentTool;
    use pixy_ai::types::Tool;
    use serde_json::json;

    #[cfg(unix)]
    #[test]
    fn bridge_commands_link_to_the_injected_executable() {
        let temp = tempfile::tempdir().unwrap();
        let executable = temp.path().join("host-pixy");
        let environment = SessionEnvironment::new(temp.path(), temp.path(), |_| None)
            .with_executable_path(Ok(executable.clone()));

        install_bridge_commands(temp.path(), &environment).unwrap();

        for name in ["pixy", "webfetch", "mcp"] {
            assert_eq!(
                std::fs::read_link(temp.path().join(name)).unwrap(),
                executable
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn bridge_uses_a_private_short_directory_when_tmpdir_is_too_long() {
        let temp = tempfile::tempdir().unwrap();
        let long = temp.path().join("long".repeat(40));
        std::fs::create_dir(&long).unwrap();
        assert!(SocketAddr::from_pathname(long.join("tool.sock")).is_err());

        let (first, socket) = bridge_endpoint(&long).unwrap();
        let (second, _) = bridge_endpoint(&long).unwrap();

        assert!(SocketAddr::from_pathname(&socket).is_ok());
        assert_eq!(socket.parent(), Some(first.path()));
        assert_ne!(first.path(), second.path());
        assert_eq!(
            first.path().metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn named_pipe_accepts_the_call_token_and_rejects_an_unknown_one() {
        use crate::core::{
            sdk::{CreateAgentSessionOptions, create_agent_session},
            session_environment::SessionEnvironment,
            settings_manager::SettingsManager,
        };
        use tokio::net::windows::named_pipe::ClientOptions;

        let temp = tempfile::tempdir().unwrap();
        let temp_path = temp.path().to_string_lossy().into_owned();
        let environment = SessionEnvironment::new(temp.path(), temp.path(), move |name| {
            (name == "TEMP").then(|| temp_path.clone())
        })
        .with_executable_path(std::env::current_exe());
        let settings = SettingsManager::in_memory(
            &environment,
            serde_json::Map::from_iter([("toolMode".to_owned(), json!("shell"))]),
            Default::default(),
        );
        let session = create_agent_session(
            &environment,
            CreateAgentSessionOptions {
                agent_dir: Some(temp.path().join("agent")),
                settings_manager: Some(Arc::new(Mutex::new(settings))),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .session;
        let commands = BashCommands::new(&session.inner);
        let mut env = EnvOverrides::from([("Path".to_owned(), Some(r"C:\Git\bin".to_owned()))]);
        let _call = commands
            .begin("bash-call".to_owned(), None, &mut env)
            .await
            .unwrap();
        assert_eq!(
            std::env::split_paths(env["Path"].as_deref().unwrap()).last(),
            Some(PathBuf::from(r"C:\Git\bin"))
        );
        let socket = env[SOCKET_ENV].as_deref().unwrap();
        let token = env[CALL_ENV].as_deref().unwrap();
        let unknown = Uuid::new_v4().to_string();
        for (token, command, args, valid) in [
            (unknown.as_str(), LIST, Value::Null, false),
            (token, LIST, Value::Null, true),
            (token, TASK, json!({"action": "list"}), true),
        ] {
            let reply = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                let mut stream = BufReader::new(ClientOptions::new().open(socket).unwrap());
                let request = json!({"call": token, "tool": command, "args": args});
                stream
                    .write_all(format!("{request}\n").as_bytes())
                    .await
                    .unwrap();
                let mut reply = String::new();
                stream.read_line(&mut reply).await.unwrap();
                assert!(reply.ends_with('\n'));
                serde_json::from_str::<Response>(&reply).unwrap()
            })
            .await
            .unwrap();
            assert_eq!(reply.ok, valid);
            if valid {
                if command == TASK {
                    assert_eq!(reply.text, "No tasks.");
                } else {
                    assert!(reply.text.lines().any(|line| line.starts_with("read ")));
                }
                assert!(reply.error.is_none());
            } else {
                assert_eq!(
                    reply.error.as_deref(),
                    Some("Invalid or expired Bash tool call")
                );
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_command_files_quote_the_executable_and_forward_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let environment = SessionEnvironment::new(dir.path(), dir.path(), |_| None)
            .with_executable_path(Ok(PathBuf::from(r"C:\Program Files\Pixy's 100%\pixy.exe")));
        install_bridge_commands(dir.path(), &environment).unwrap();
        for name in ["pixy", "webfetch", "mcp"] {
            assert_eq!(
                std::fs::read_to_string(dir.path().join(name)).unwrap(),
                format!(
                    "#!/bin/sh\nexec 'C:/Program Files/Pixy'\\''s 100%/pixy.exe' --pixy-tool-command {name} \"$@\"\n"
                )
            );
            assert_eq!(
                std::fs::read_to_string(dir.path().join(format!("{name}.cmd"))).unwrap(),
                format!(
                    "@echo off\r\nsetlocal DisableDelayedExpansion\r\n\"C:\\Program Files\\Pixy's 100%%\\pixy.exe\" --pixy-tool-command {name} %*\r\n"
                )
            );
        }
    }

    #[test]
    fn bash_mcp_list_groups_raw_tool_names_by_server() {
        let make_tool = |name: &str, identity: Option<(&str, &str)>, description: &str| {
            CallableTool {
                tool: Arc::new(AgentTool::new(
                    Tool {
                        name: name.to_owned(),
                        description: description.to_owned(),
                        parameters: json!({"type": "object", "properties": {"id": {}}, "required": ["id"]}),
                        constrained_sampling: None,
                    },
                    name,
                    Arc::new(|_| Box::pin(async { Ok(AgentToolResult::default()) })),
                )),
                mcp_identity: identity.map(|(server, tool)| McpToolIdentity::Tool {
                    server: server.to_owned(),
                    tool: tool.to_owned(),
                }),
            }
        };
        let tools = [
            make_tool(
                "mcp__tracker_extra__get_issue",
                Some(("tracker-extra", "get_issue")),
                "Get another issue.",
            ),
            make_tool(
                "mcp__tracker__list_issues",
                Some(("tracker", "list_issues")),
                "List issues.",
            ),
            make_tool("read", None, "Read a file."),
            make_tool(
                "mcp__tracker__get_issue_0a1b2c3d",
                Some(("tracker", "get-issue")),
                "Get an issue. More detail.",
            ),
        ];
        assert_eq!(
            mcp_list_text(vec!["waiting".to_owned(), "tracker".to_owned()], &tools),
            concat!(
                "tracker:\n",
                "  get-issue {id} - Get an issue.\n",
                "  list_issues {id} - List issues.\n",
                "tracker-extra:\n",
                "  get_issue {id} - Get another issue.\n",
                "waiting:",
            )
        );
    }

    #[test]
    fn bash_mcp_search_matches_the_catalog_without_executing_tools() {
        let make_tool =
            |name: &str, identity: Option<(&str, &str)>, description: &str| CallableTool {
                tool: Arc::new(AgentTool::new(
                    Tool {
                        name: name.to_owned(),
                        description: description.to_owned(),
                        parameters: json!({"type": "object"}),
                        constrained_sampling: None,
                    },
                    name,
                    Arc::new(|_| panic!("catalog search executed a tool")),
                )),
                mcp_identity: identity.map(|(server, tool)| McpToolIdentity::Tool {
                    server: server.to_owned(),
                    tool: tool.to_owned(),
                }),
            };
        let tools = [
            make_tool(
                "mcp__z__list",
                Some(("z", "list")),
                "List tickets. Works with issues.",
            ),
            make_tool(
                "mcp__a__get_issue",
                Some(("a", "get-issue")),
                "Get one record. More detail.",
            ),
            make_tool("read", None, "Read issues."),
        ];
        assert_eq!(
            mcp_search_text("IsSUe", &tools),
            "a get-issue - Get one record.\nz list - List tickets."
        );
        assert!(mcp_search_text("absent", &tools).is_empty());
    }

    #[test]
    fn bash_mcp_results_select_and_format_the_payload() {
        for (result, pretty, text, verbatim) in [
            (
                json!({"structuredContent":{"n":1},"content":[{"type":"text","text":"unused"}]}),
                false,
                r#"{"n":1}"#,
                false,
            ),
            (
                json!({"structuredContent":{"n":1},"content":[]}),
                true,
                "{\n  \"n\": 1\n}",
                false,
            ),
            (
                json!({"structuredContent":null,"content":[{"type":"text","text":"unused"}]}),
                false,
                "null",
                false,
            ),
            (
                json!({"content":[{"type":"text","text":"  raw\ntext  "}]}),
                true,
                "  raw\ntext  ",
                true,
            ),
            (
                json!({"content":[{"type":"text","text":"annotated","annotations":{}}]}),
                false,
                r#"[{"type":"text","text":"annotated","annotations":{}}]"#,
                false,
            ),
            (
                json!({"content":[{"type":"text","text":"one"},{"type":"text","text":"two"}]}),
                false,
                r#"[{"type":"text","text":"one"},{"type":"text","text":"two"}]"#,
                false,
            ),
            (json!({"content":[]}), false, "[]", false),
        ] {
            let payload = McpOutput::select(&result).unwrap();
            let response = mcp_response(payload, pretty, false);
            let mut stdout = Vec::new();
            assert_eq!(write_response(response, &mut stdout).unwrap(), 0);
            if verbatim {
                assert_eq!(stdout, text.as_bytes());
            } else {
                assert_eq!(stdout, format!("{text}\n").as_bytes());
            }
        }
        let result = json!({"content":[{"type":"text","text":"Tool error"}],"isError":true});
        let response = mcp_response(McpOutput::select(&result).unwrap(), false, true);
        let mut stdout = Vec::new();
        assert_eq!(write_response(response, &mut stdout).unwrap(), 1);
        assert_eq!(stdout, b"Tool error");
    }

    #[tokio::test]
    async fn bash_commands_reply_to_invalid_requests_in_process() {
        let state = BridgeState {
            session: Weak::new(),
            tasks: Arc::default(),
            calls: Mutex::default(),
        };
        for (request, error) in [
            ("not json\n", "Invalid tool request"),
            (
                "{\"call\":\"expired\",\"tool\":\"--list\",\"args\":null}\n",
                "Invalid or expired Bash tool call",
            ),
        ] {
            let (client, server) = tokio::io::duplex(1024);
            let (served, reply) = tokio::join!(serve_request(server, &state), async {
                let mut client = BufReader::new(client);
                client.write_all(request.as_bytes()).await.unwrap();
                let mut line = String::new();
                client.read_line(&mut line).await.unwrap();
                assert!(line.ends_with('\n'));
                serde_json::from_str::<Response>(&line).unwrap()
            });
            served.unwrap();
            assert!(!reply.ok);
            assert!(reply.text.is_empty());
            assert!(reply.error.unwrap().starts_with(error));
        }
    }
}

#[cfg(all(test, unix))]
mod task_tests;
