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

#[cfg(any(windows, test))]
fn is_current_user_pipe(
    owner_is_user: bool,
    owner_is_default: bool,
    server_is_user: Option<bool>,
) -> bool {
    owner_is_user || (owner_is_default && server_is_user == Some(true))
}

#[cfg(any(windows, test))]
fn require_current_user_owner(owner_matches: io::Result<bool>) -> io::Result<()> {
    if matches!(owner_matches, Ok(true)) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "named pipe is not owned by the current user",
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::{is_current_user_pipe, require_current_user_owner};

    #[test]
    fn accepts_matching_owner() {
        assert!(require_current_user_owner(Ok(true)).is_ok());
    }

    #[test]
    fn refuses_different_owner() {
        let error = require_current_user_owner(Ok(false)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn refuses_failed_owner_lookup() {
        let error = require_current_user_owner(Err(io::ErrorKind::NotFound.into())).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn default_owner_requires_a_verified_same_user_server() {
        for server in [Some(true), Some(false), None] {
            assert!(is_current_user_pipe(true, false, server));
            assert!(is_current_user_pipe(true, true, server));
            assert!(!is_current_user_pipe(false, false, server));
            assert_eq!(
                is_current_user_pipe(false, true, server),
                server == Some(true)
            );
        }
    }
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
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        path::{Path, PathBuf},
        ptr::null_mut,
        time::Duration,
    };

    use sha2::{Digest, Sha256};
    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};
    use windows_sys::Win32::{
        Foundation::{ERROR_SUCCESS, HANDLE, LocalFree},
        Security::{
            Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT},
            EqualSid, GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
            TOKEN_INFORMATION_CLASS, TOKEN_OWNER, TOKEN_QUERY, TOKEN_USER, TokenOwner, TokenUser,
        },
        System::{
            Pipes::GetNamedPipeServerProcessId,
            Threading::{
                GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
            },
        },
    };

    use super::{BoxedStream, is_current_user_pipe, require_current_user_owner};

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
                Ok(pipe) => {
                    require_current_user_owner(pipe_owner_matches_current_user(&pipe))?;
                    return Ok(Box::new(pipe));
                }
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

    struct SecurityDescriptor(PSECURITY_DESCRIPTOR);

    impl Drop for SecurityDescriptor {
        fn drop(&mut self) {
            // SAFETY: null or allocated by GetSecurityInfo (released with LocalFree), freed once here.
            unsafe { LocalFree(self.0) };
        }
    }

    fn pipe_owner_matches_current_user(pipe: &NamedPipeClient) -> io::Result<bool> {
        let mut descriptor = SecurityDescriptor(null_mut());
        let mut owner = null_mut();
        // SAFETY: `pipe` owns the live handle and every out pointer is a local outliving the call.
        let status = unsafe {
            GetSecurityInfo(
                pipe.as_raw_handle(),
                SE_KERNEL_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                null_mut(),
                null_mut(),
                &mut descriptor.0,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        if owner.is_null() {
            return Ok(false);
        }

        // SAFETY: GetCurrentProcess returns a pseudo handle that needs no closing.
        let process = unsafe { GetCurrentProcess() };
        let token = process_token(process)?;
        let user = token_information(&token, TokenUser)?;
        // SAFETY: the aligned buffer contains TOKEN_USER and keeps its SID alive.
        let user_sid = unsafe { (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid };
        if user_sid.is_null() {
            return Ok(false);
        }
        // SAFETY: both SIDs are non-null and their containing buffers are alive.
        let owner_is_user = unsafe { EqualSid(owner, user_sid) } != 0;
        if owner_is_user {
            return Ok(is_current_user_pipe(true, false, None));
        }

        let default_owner = token_information(&token, TokenOwner)?;
        // SAFETY: the aligned buffer contains TOKEN_OWNER and keeps its SID alive.
        let default_sid = unsafe { (*default_owner.as_ptr().cast::<TOKEN_OWNER>()).Owner };
        // SAFETY: both SIDs stay alive for the comparison, which is skipped for a null SID.
        let owner_is_default =
            !default_sid.is_null() && unsafe { EqualSid(owner, default_sid) } != 0;
        let server_is_user = owner_is_default
            .then(|| {
                let token = pipe_server_token(pipe)?;
                let server = token_information(&token, TokenUser)?;
                // SAFETY: the aligned buffer contains TOKEN_USER and keeps its SID alive.
                let server_sid = unsafe { (*server.as_ptr().cast::<TOKEN_USER>()).User.Sid };
                // SAFETY: both SIDs stay alive for the comparison, which is skipped for a null SID.
                let matches =
                    !server_sid.is_null() && unsafe { EqualSid(user_sid, server_sid) } != 0;
                Ok::<_, io::Error>(matches)
            })
            .and_then(Result::ok);
        Ok(is_current_user_pipe(
            owner_is_user,
            owner_is_default,
            server_is_user,
        ))
    }

    fn pipe_server_token(pipe: &NamedPipeClient) -> io::Result<OwnedHandle> {
        let mut pid = 0;
        // SAFETY: the pipe handle is live and pid is a valid out pointer.
        if unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: OpenProcess accepts a process ID and returns a handle or null on failure.
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: OpenProcess returned a handle that this function owns.
        let process = unsafe { OwnedHandle::from_raw_handle(process) };
        process_token(process.as_raw_handle())
    }

    fn process_token(process: HANDLE) -> io::Result<OwnedHandle> {
        let mut token = null_mut();
        // SAFETY: `token` is a valid out pointer for the opened token handle.
        if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: OpenProcessToken succeeded, so `token` is an open handle this function owns.
        Ok(unsafe { OwnedHandle::from_raw_handle(token) })
    }

    fn token_information(
        token: &OwnedHandle,
        class: TOKEN_INFORMATION_CLASS,
    ) -> io::Result<Vec<u64>> {
        let mut size = 0;
        // SAFETY: a null buffer with length 0 asks only for the required size in `size`.
        unsafe { GetTokenInformation(token.as_raw_handle(), class, null_mut(), 0, &mut size) };
        if size == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buffer = vec![0u64; (size as usize).div_ceil(size_of::<u64>())];
        // SAFETY: the buffer holds at least `size` bytes and is aligned for the token structs.
        let read = unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                class,
                buffer.as_mut_ptr().cast(),
                size,
                &mut size,
            )
        };
        if read == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(buffer)
    }
}
