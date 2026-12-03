//! The local socket: a Unix domain socket in the agent directory, a named pipe on Windows.

use std::{future::Future, io, path::PathBuf, sync::Arc};

use pixy_core::{config::get_agent_dir, core::session_environment::SessionEnvironment};

use crate::host::Host;

/// Where clients connect: `serve.sock` in the agent directory, or a pipe named after it.
pub fn endpoint(environment: &SessionEnvironment) -> io::Result<PathBuf> {
    let agent_dir = get_agent_dir(environment)?;
    Ok(pixy_serve_client::endpoint_in(&agent_dir))
}

/// Listens until `shutdown` resolves, then closes every session.
pub async fn run(host: Arc<Host>, shutdown: impl Future<Output = ()>) -> io::Result<()> {
    let endpoint = endpoint(host.environment())?;
    platform::listen(host.clone(), endpoint, shutdown).await?;
    host.shutdown().await;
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

    use tokio::net::{UnixListener, UnixStream};

    use crate::host::Host;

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
        let owner = file.metadata()?.uid();
        Ok((file, owner))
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
    ) -> io::Result<()> {
        prepare(&endpoint)?;
        let (_lock, owner) = take_lock(&endpoint)?;
        clear_stale(&endpoint, owner).await?;
        let listener = UnixListener::bind(&endpoint)?;
        std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600))?;
        tokio::pin!(shutdown);
        let outcome = loop {
            tokio::select! {
                () = &mut shutdown => break Ok(()),
                accepted = listener.accept() => {
                    let (stream, _) = match accepted {
                        Ok(accepted) => accepted,
                        Err(error) => break Err(error),
                    };
                    if stream.peer_cred().is_ok_and(|peer| peer.uid() == owner) {
                        let (reader, writer) = stream.into_split();
                        tokio::spawn(host.clone().serve_connection(reader, writer));
                    }
                }
            }
        };
        let _ = std::fs::remove_file(&endpoint);
        outcome
    }
}

#[cfg(windows)]
mod platform {
    use std::{future::Future, io, path::PathBuf, sync::Arc};

    use tokio::net::windows::named_pipe::ServerOptions;

    use crate::host::Host;

    pub async fn listen(
        host: Arc<Host>,
        endpoint: PathBuf,
        shutdown: impl Future<Output = ()>,
    ) -> io::Result<()> {
        let name = endpoint.into_os_string();
        let mut server = ServerOptions::new()
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .create(&name)?;
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                () = &mut shutdown => return Ok(()),
                connected = server.connect() => {
                    connected?;
                    let next = ServerOptions::new()
                        .reject_remote_clients(true)
                        .create(&name)?;
                    let stream = std::mem::replace(&mut server, next);
                    let (reader, writer) = tokio::io::split(stream);
                    tokio::spawn(host.clone().serve_connection(reader, writer));
                }
            }
        }
    }
}
