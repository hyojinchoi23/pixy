use std::{fmt, io};

/// Why a client call failed.
#[derive(Debug)]
pub enum ClientError {
    /// The socket could not be opened or broke while writing.
    Io(io::Error),
    /// The connection is down. The client is reconnecting if its policy allows; retry later.
    Disconnected,
    /// The client was shut down or gave up reconnecting.
    Closed,
    /// No response arrived within `ClientConfig::request_timeout`.
    Timeout,
    /// The host answered with `success: false`.
    Command(String),
    /// The host sent something this client does not understand.
    Protocol(String),
    /// The session is already followed by this client.
    AlreadyAttached(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "connection error: {error}"),
            Self::Disconnected => formatter.write_str("the connection to pixy serve is down"),
            Self::Closed => formatter.write_str("the pixy serve client is closed"),
            Self::Timeout => formatter.write_str("pixy serve did not answer in time"),
            Self::Command(message) => formatter.write_str(message),
            Self::Protocol(message) => write!(formatter, "unexpected message: {message}"),
            Self::AlreadyAttached(session) => {
                write!(formatter, "session {session} is already attached")
            }
        }
    }
}

impl std::error::Error for ClientError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for ClientError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}
