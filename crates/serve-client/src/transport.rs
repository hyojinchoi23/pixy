use std::{
    future::Future,
    io,
    path::{Path, PathBuf},
    pin::Pin,
};

use tokio::io::{AsyncRead, AsyncWrite};

pub const SOCKET_NAME: &str = "serve.sock";

/// A duplex byte stream to the host.
pub trait HostStream: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> HostStream for T {}

pub type BoxedStream = Box<dyn HostStream>;

/// Opens connections to the host. The client calls it again after every disconnect.
pub trait Connector: Send + Sync + 'static {
    fn connect(&self) -> Pin<Box<dyn Future<Output = io::Result<BoxedStream>> + Send + '_>>;
}

/// Connects to the host's local socket: a Unix domain socket, or a named pipe on Windows.
#[derive(Clone, Debug)]
pub struct SocketConnector {
    endpoint: PathBuf,
}

impl SocketConnector {
    pub fn new(endpoint: impl Into<PathBuf>) -> Self {
        Self {
            endpoint: endpoint.into(),
        }
    }

    pub fn endpoint(&self) -> &Path {
        &self.endpoint
    }
}

impl Connector for SocketConnector {
    fn connect(&self) -> Pin<Box<dyn Future<Output = io::Result<BoxedStream>> + Send + '_>> {
        Box::pin(async move { platform::open(&self.endpoint).await })
    }
}

/// Where the host listens for an agent directory: `serve.sock` inside it, or on Windows a pipe
/// named after the directory.
pub fn endpoint_in(agent_dir: &Path) -> PathBuf {
    platform::endpoint_in(agent_dir)
}

#[cfg(unix)]
mod platform {
    use std::{
        io,
        path::{Path, PathBuf},
    };

    use tokio::net::UnixStream;

    use super::{BoxedStream, SOCKET_NAME};

    pub fn endpoint_in(agent_dir: &Path) -> PathBuf {
        agent_dir.join(SOCKET_NAME)
    }

    pub async fn open(endpoint: &Path) -> io::Result<BoxedStream> {
        Ok(Box::new(UnixStream::connect(endpoint).await?))
    }
}

#[cfg(windows)]
mod platform {
    use std::{
        io,
        path::{Path, PathBuf},
        time::Duration,
    };

    use sha2::{Digest, Sha256};
    use tokio::net::windows::named_pipe::ClientOptions;

    use super::BoxedStream;

    const ERROR_PIPE_BUSY: i32 = 231;
    const BUSY_RETRIES: usize = 20;

    pub fn endpoint_in(agent_dir: &Path) -> PathBuf {
        let digest = Sha256::digest(agent_dir.to_string_lossy().to_lowercase().as_bytes());
        let tag: String = digest
            .iter()
            .take(8)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        PathBuf::from(format!(r"\\.\pipe\pixy-serve-{tag}"))
    }

    pub async fn open(endpoint: &Path) -> io::Result<BoxedStream> {
        let name = endpoint.as_os_str();
        let mut attempts = 0;
        loop {
            match ClientOptions::new().open(name) {
                Ok(pipe) => return Ok(Box::new(pipe)),
                Err(error)
                    if error.raw_os_error() == Some(ERROR_PIPE_BUSY) && attempts < BUSY_RETRIES =>
                {
                    attempts += 1;
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                Err(error) => return Err(error),
            }
        }
    }
}
