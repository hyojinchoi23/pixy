//! The local socket: a Unix domain socket in the agent directory, a named pipe on Windows.

use std::{future::Future, io, path::PathBuf, sync::Arc};

use pixy_core::{config::get_agent_dir, core::session_environment::SessionEnvironment};
use tokio::task::JoinSet;

use crate::host::{Host, SHUTDOWN_WAIT};

/// Where clients connect: `serve.sock` in the agent directory, or a pipe named after it.
pub fn endpoint(environment: &SessionEnvironment) -> io::Result<PathBuf> {
    let agent_dir = get_agent_dir(environment)?;
    Ok(pixy_serve_client::endpoint_in(&agent_dir))
}

/// Listens until `shutdown` resolves, then closes every session.
pub async fn run(host: Arc<Host>, shutdown: impl Future<Output = ()>) -> io::Result<()> {
    let endpoint = endpoint(host.environment())?;
    let mut connections = JoinSet::new();
    let requested = async {
        tokio::select! {
            () = shutdown => host.request_shutdown(),
            () = host.shutdown_requested.cancelled() => {},
        }
    };
    let bound = platform::listen(host.clone(), endpoint, requested, &mut connections).await?;
    host.shutdown().await;
    drop(bound);
    host.shutdown_complete.cancel();
    let _ = tokio::time::timeout(SHUTDOWN_WAIT, async {
        while connections.join_next().await.is_some() {}
    })
    .await;
    Ok(())
}

#[cfg(unix)]
mod platform {
    use std::{
        future::Future,
        io,
        os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        path::{Path, PathBuf},
        sync::Arc,
    };

    use tokio::{
        net::{UnixListener, UnixStream},
        task::JoinSet,
    };

    use crate::host::Host;

    pub struct BoundEndpoint {
        socket: PathBuf,
        _lock: std::fs::File,
    }

    impl Drop for BoundEndpoint {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.socket);
            let _ = std::fs::remove_file(self.socket.with_extension("lock"));
        }
    }

    fn prepare(endpoint: &Path) -> io::Result<()> {
        if let Some(parent) = endpoint.parent() {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)?;
        }
        Ok(())
    }

    fn take_lock(endpoint: &Path) -> io::Result<(std::fs::File, u32)> {
        let lock_path = endpoint.with_extension("lock");
        loop {
            let file = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .mode(0o600)
                .open(&lock_path)?;
            match file.try_lock() {
                Ok(()) => {}
                Err(std::fs::TryLockError::WouldBlock) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AddrInUse,
                        format!("pixy serve is already running at {}", endpoint.display()),
                    ));
                }
                Err(std::fs::TryLockError::Error(error)) => return Err(error),
            }
            let held = file.metadata()?;
            match std::fs::metadata(&lock_path) {
                Ok(linked) if (held.dev(), held.ino()) == (linked.dev(), linked.ino()) => {
                    return Ok((file, held.uid()));
                }
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
    }

    async fn clear_stale(endpoint: &Path, owner: u32) -> io::Result<()> {
        let metadata = match std::fs::symlink_metadata(endpoint) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        if !metadata.file_type().is_socket() || metadata.uid() != owner {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "{} exists and is not a socket owned by this user",
                    endpoint.display()
                ),
            ));
        }
        if UnixStream::connect(endpoint).await.is_ok() {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                format!("pixy serve is already running at {}", endpoint.display()),
            ));
        }
        std::fs::remove_file(endpoint)
    }

    pub async fn listen(
        host: Arc<Host>,
        endpoint: PathBuf,
        shutdown: impl Future<Output = ()>,
        connections: &mut JoinSet<()>,
    ) -> io::Result<BoundEndpoint> {
        prepare(&endpoint)?;
        let (lock, owner) = take_lock(&endpoint)?;
        clear_stale(&endpoint, owner).await?;
        let listener = UnixListener::bind(&endpoint)?;
        let bound = BoundEndpoint {
            socket: endpoint,
            _lock: lock,
        };
        std::fs::set_permissions(&bound.socket, std::fs::Permissions::from_mode(0o600))?;
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                biased;
                () = &mut shutdown => return Ok(bound),
                _ = connections.join_next(), if !connections.is_empty() => {},
                accepted = listener.accept() => {
                    let (stream, _) = accepted?;
                    if stream.peer_cred().is_ok_and(|peer| peer.uid() == owner) {
                        let (reader, writer) = stream.into_split();
                        connections.spawn(host.clone().serve_connection(reader, writer));
                    }
                }
            }
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::{future::Future, io, path::PathBuf, sync::Arc};

    use tokio::{
        net::windows::named_pipe::{NamedPipeServer, ServerOptions},
        task::JoinSet,
    };

    use crate::host::Host;

    pub async fn listen(
        host: Arc<Host>,
        endpoint: PathBuf,
        shutdown: impl Future<Output = ()>,
        connections: &mut JoinSet<()>,
    ) -> io::Result<NamedPipeServer> {
        let name = endpoint.into_os_string();
        let mut server = ServerOptions::new()
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .create(&name)?;
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                biased;
                () = &mut shutdown => return Ok(server),
                _ = connections.join_next(), if !connections.is_empty() => {},
                connected = server.connect() => {
                    connected?;
                    let next = ServerOptions::new()
                        .reject_remote_clients(true)
                        .create(&name)?;
                    let stream = std::mem::replace(&mut server, next);
                    let (reader, writer) = tokio::io::split(stream);
                    connections.spawn(host.clone().serve_connection(reader, writer));
                }
            }
        }
    }
}
