use std::{
    io,
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    thread,
    time::Duration,
};

use pixy_serve_client::{
    Client, ClientConfig, ClientError, Connector, PROTOCOL_VERSION, ReconnectPolicy,
    SocketConnector, endpoint_in,
};
use tokio::{
    sync::oneshot,
    time::{Instant, sleep},
};

use super::{
    environment::Environment,
    error::{BridgeError, ErrorKind},
    wire::{ConnectInfo, text},
};

pub const EXECUTABLE: &str = if cfg!(windows) { "pixy.exe" } else { "pixy" };
const START_TIMEOUT: Duration = Duration::from_secs(10);
const FIRST_DELAY: Duration = Duration::from_millis(50);
const MAX_DELAY: Duration = Duration::from_secs(1);
const RECONNECT_ATTEMPTS: u32 = 5;

pub struct Launched {
    pub client: Client,
    pub info: ConnectInfo,
    pub pid: Option<u32>,
}

struct Serve {
    pid: u32,
    exit: oneshot::Receiver<io::Result<ExitStatus>>,
}

pub async fn connect_or_launch(
    environment: &Environment,
    sidecar: Option<&Path>,
) -> Result<Launched, BridgeError> {
    let agent_dir = environment.agent_dir()?;
    let endpoint = endpoint_in(&agent_dir);
    let info = |started| ConnectInfo {
        agent_dir: text(&agent_dir),
        endpoint: text(&endpoint),
        started,
        protocol: PROTOCOL_VERSION,
    };
    match open(&endpoint).await {
        Ok(client) => {
            return Ok(Launched {
                client,
                info: info(false),
                pid: None,
            });
        }
        Err(ClientError::Io(_)) => {}
        Err(error) => return Err(error.into()),
    }
    let program = find_pixy(environment, sidecar)?;
    let mut serve = spawn_serve(&program, &agent_dir, environment)?;
    let client = wait_for_serve(&endpoint, &mut serve).await?;
    Ok(Launched {
        client,
        info: info(true),
        pid: Some(serve.pid),
    })
}

async fn open(endpoint: &Path) -> Result<Client, ClientError> {
    let config = ClientConfig {
        reconnect: Some(ReconnectPolicy {
            max_attempts: Some(RECONNECT_ATTEMPTS),
            ..ReconnectPolicy::default()
        }),
        ..ClientConfig::default()
    };
    Client::connect_with(SocketConnector::new(endpoint), config).await
}

pub(super) async fn serve_is_gone(environment: &Environment) -> bool {
    let Ok(agent_dir) = environment.agent_dir() else {
        return false;
    };
    SocketConnector::new(endpoint_in(&agent_dir))
        .connect()
        .await
        .is_err_and(|error| {
            matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            )
        })
}

fn find_pixy(environment: &Environment, sidecar: Option<&Path>) -> Result<PathBuf, BridgeError> {
    if let Some(program) = environment.get("PIXY_DESKTOP_PIXY") {
        return Ok(std::path::absolute(program)?);
    }
    if let Some(sidecar) = sidecar.filter(|sidecar| sidecar.is_file()) {
        return Ok(std::path::absolute(sidecar)?);
    }
    let program = environment
        .path_dirs()
        .into_iter()
        .map(|dir| dir.join(EXECUTABLE))
        .find(|candidate| candidate.is_file())
        .ok_or_else(|| {
            BridgeError::new(
                ErrorKind::ServeNotFound,
                "Pixy was not found, so install pixy or set PIXY_DESKTOP_PIXY to its path.",
            )
        })?;
    Ok(std::path::absolute(program)?)
}

fn serve_command(program: &Path, agent_dir: &Path, home: Option<&Path>) -> Command {
    let mut command = Command::new(program);
    command
        .arg("serve")
        .env("PIXY_CODING_AGENT_DIR", agent_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(home) = home.filter(|home| home.is_dir()) {
        command.current_dir(home);
    }
    detach(&mut command);
    command
}

fn spawn_reaped(mut command: Command) -> io::Result<Serve> {
    let mut child = command.spawn()?;
    let pid = child.id();
    let (status, exit) = oneshot::channel();
    thread::Builder::new()
        .name("pixy-serve-exit".into())
        .spawn(move || {
            status.send(child.wait()).ok();
        })?;
    Ok(Serve { pid, exit })
}

fn configured_serve_command(
    program: &Path,
    agent_dir: &Path,
    environment: &Environment,
) -> Command {
    let mut command = serve_command(program, agent_dir, environment.home().as_deref());
    if let Some(package_dir) = environment.get("PIXY_PACKAGE_DIR") {
        command.env("PIXY_PACKAGE_DIR", package_dir);
    }
    command
}

fn spawn_serve(
    program: &Path,
    agent_dir: &Path,
    environment: &Environment,
) -> Result<Serve, BridgeError> {
    spawn_reaped(configured_serve_command(program, agent_dir, environment)).map_err(|error| {
        BridgeError::new(
            ErrorKind::ServeStartFailed,
            format!(
                "Pixy serve could not start from {}: {error}.",
                program.display()
            ),
        )
    })
}

#[cfg(unix)]
fn detach(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
}

#[cfg(windows)]
fn detach(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
}

async fn wait_for_serve(endpoint: &Path, serve: &mut Serve) -> Result<Client, BridgeError> {
    let deadline = Instant::now() + START_TIMEOUT;
    let mut delay = FIRST_DELAY;
    loop {
        let error = match open(endpoint).await {
            Ok(client) => return Ok(client),
            Err(error @ (ClientError::Protocol(_) | ClientError::VersionMismatch { .. })) => {
                return Err(error.into());
            }
            Err(error) => error,
        };
        if let Ok(exit) = serve.exit.try_recv() {
            let status = exit?;
            return Err(BridgeError::new(
                ErrorKind::ServeStartFailed,
                format!("Pixy serve stopped before it accepted connections ({status})."),
            ));
        }
        if Instant::now() + delay > deadline {
            return Err(BridgeError::new(
                ErrorKind::ServeStartFailed,
                format!("Pixy serve did not accept connections within 10 seconds: {error}."),
            ));
        }
        sleep(delay).await;
        delay = (delay * 2).min(MAX_DELAY);
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;

    #[test]
    fn explicitly_sets_the_child_package_directory_from_the_environment() {
        let environment = Environment::new([("PIXY_PACKAGE_DIR", "/test/packages/coding-agent")]);
        let command =
            configured_serve_command(Path::new("/pixy"), Path::new("/agent"), &environment);
        assert!(command.get_envs().any(|(key, value)| {
            key == "PIXY_PACKAGE_DIR"
                && value == Some(std::ffi::OsStr::new("/test/packages/coding-agent"))
        }));
    }

    #[test]
    fn serve_starts_in_the_home_directory_with_the_agent_dir() {
        let home = tempfile::tempdir().unwrap();
        let agent = home.path().join("agent");
        let command = serve_command(Path::new("/opt/pixy/pixy"), &agent, Some(home.path()));
        assert_eq!(command.get_current_dir(), Some(home.path()));
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [OsStr::new("serve")]
        );
        let agent_dir = command
            .get_envs()
            .find(|(name, _)| *name == OsStr::new("PIXY_CODING_AGENT_DIR"))
            .and_then(|(_, value)| value);
        assert_eq!(agent_dir, Some(agent.as_os_str()));
    }

    #[test]
    fn serve_keeps_the_app_directory_only_when_the_home_is_unknown() {
        let command = serve_command(Path::new("/opt/pixy/pixy"), Path::new("/srv/agent"), None);
        assert_eq!(command.get_current_dir(), None);
    }

    #[test]
    fn resolves_the_relative_executable_before_using_the_home_directory() {
        let home = tempfile::tempdir().unwrap();
        let relative = Path::new("bin").join(EXECUTABLE);
        let vars = Environment::new([("PIXY_DESKTOP_PIXY", relative.as_os_str())]);
        let program = find_pixy(&vars, None).unwrap();
        let expected = std::path::absolute(".").unwrap().join(relative);
        let command = serve_command(&program, &home.path().join("agent"), Some(home.path()));
        assert_eq!(command.get_program(), expected.as_os_str());
        assert_eq!(command.get_current_dir(), Some(home.path()));
    }

    #[test]
    fn serve_keeps_the_app_directory_when_home_is_missing_or_is_a_file() {
        let home = tempfile::NamedTempFile::new().unwrap();
        let missing = home.path().join("missing");
        for unusable in [home.path(), &missing] {
            let command = serve_command(
                Path::new(EXECUTABLE),
                Path::new("/srv/agent"),
                Some(unusable),
            );
            assert_eq!(command.get_current_dir(), None);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn collects_the_exit_of_the_launched_process_so_it_leaves_no_zombie() {
        let mut command = Command::new("sh");
        command.args(["-c", "exit 3"]);
        let serve = spawn_reaped(command).unwrap();
        let status = serve.exit.await.unwrap().unwrap();
        assert_eq!(status.code(), Some(3));
        let still_there = Command::new("kill")
            .args(["-0", &serve.pid.to_string()])
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(!still_there.success(), "pid {} was not reaped", serve.pid);
    }
}
